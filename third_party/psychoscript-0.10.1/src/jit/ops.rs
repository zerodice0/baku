//! What each instruction compiles to. An instruction takes nothing off the stack and writes nothing before its last
//! check, so that its exits find the state it started from.
#![allow(unsafe_code)]

use std::mem::offset_of;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F32, F64, I8, I32, I64};
use cranelift_codegen::ir::{BlockArg, InstBuilder, MemFlagsData, Value};

use super::compile::{Comp, Flow, Fr, Sv, Ty, flags, tag, whole};
use super::helpers;
use super::unit::{Cell, LEFT, STEP_DONE, callable, pure_native};
use crate::builtins::bytes::Elem;
use crate::bytecode::{
    Arith, Capture, LOCAL_OP_ADD, LOCAL_OP_ADD_I, LOCAL_OP_DIV, LOCAL_OP_DIV_I, LOCAL_OP_GET_ELEM,
    LOCAL_OP_MUL, LOCAL_OP_MUL_I, LOCAL_OP_SUB, LOCAL_OP_SUB_I, LOCAL_OP_SUB_IMM, Op,
};
use crate::object::{
    ACCESSOR, Atom, Closure, FIXED, FROZEN, FastMath, Kind, Obj, PENDING_STACK, Props, SPARSE,
    WRITABLE,
};
use crate::value::{Id, Slot};
use crate::vm::{Handler, Vm};

const PAYLOAD: i32 = offset_of!(Obj, kind) as i32 + 8;
const PROPS: i32 = offset_of!(Obj, props) as i32;

/// The most calls compiled in place inside one another.
const NESTED: usize = 7;

fn arith_of(op: Op) -> Option<Arith> {
    Some(match op {
        Op::Add => Arith::Add,
        Op::Sub => Arith::Sub,
        Op::Mul => Arith::Mul,
        Op::Div => Arith::Div,
        Op::Mod => Arith::Mod,
        Op::Lt => Arith::Lt,
        Op::Le => Arith::Le,
        Op::Gt => Arith::Gt,
        Op::Ge => Arith::Ge,
        Op::StrictEq => Arith::StrictEq,
        Op::StrictNe => Arith::StrictNe,
        _ => return None,
    })
}

fn small(k: i32) -> Sv {
    Sv::constant(Slot::finite(k as f64))
}

impl Comp<'_> {
    fn push(&mut self, mut sv: Sv) {
        sv.clean = false;
        self.st.s.push(sv);
    }

    fn drop(&mut self, n: usize) {
        let len = self.st.s.len() - n;
        self.st.s.truncate(len);
    }

    fn set(&mut self, at: usize, mut sv: Sv) {
        sv.clean = false;
        self.st.s[at] = sv;
    }

    fn top(&self, down: usize) -> usize {
        self.st.s.len() - 1 - down
    }

    /// Replaces the top `n` values.
    fn replace(&mut self, n: usize, sv: Sv) -> Flow {
        self.drop(n);
        self.push(sv);
        Flow::Next
    }

    pub(super) fn op(&mut self, op: Op) -> Flow {
        let pc = self.pc;
        if let Some(a) = arith_of(op) {
            let (i, j) = (self.top(1), self.top(0));
            return match self.binary(a, i, j) {
                Some(r) => self.replace(2, r),
                None => self.leave(),
            };
        }
        match op {
            Op::Nop => {}
            Op::Pop => self.drop(1),
            Op::Dup => self.push(self.st.s[self.top(0)]),
            Op::Dup2 => {
                let (a, b) = (self.st.s[self.top(1)], self.st.s[self.top(0)]);
                self.push(a);
                self.push(b);
            }
            Op::Swap | Op::Rot3 | Op::Rot3Back => {
                let n = if op == Op::Swap { 2 } else { 3 };
                let from = self.st.s.len() - n;
                match op {
                    Op::Rot3Back => self.st.s[from..].rotate_left(1),
                    _ => self.st.s[from..].rotate_right(1),
                }
                for v in &mut self.st.s[from..] {
                    v.clean = false;
                }
            }
            Op::Undef => self.push(Sv::constant(Slot::UNDEF)),
            Op::Null => self.push(Sv::constant(Slot::NULL)),
            Op::True => self.push(Sv::constant(Slot::TRUE)),
            Op::False => self.push(Sv::constant(Slot::FALSE)),
            Op::Uninit => self.push(Sv::constant(Slot::UNINIT)),
            Op::Int(i) => self.push(small(i)),
            Op::Const(i) => {
                let s = self.vm.consts[i as usize];
                self.push(Sv::constant(s));
            }
            Op::GetLocal(i) => {
                if !self.read_local(i) {
                    return self.leave();
                }
            }
            Op::GetLocal2(a, b) => {
                if !self.read_local(a) || !self.read_local(b) {
                    return self.leave();
                }
            }
            Op::GetLocalChk(i, _) => {
                let sv = self.st.s[self.local(i)];
                if !self.bound(sv) || !self.read_local(i) {
                    return self.leave();
                }
            }
            Op::SetLocal(i) => {
                let sv = self.st.s[self.top(0)];
                self.drop(1);
                let at = self.local(i);
                self.set(at, sv);
            }
            Op::This => {
                let sv = self.st.s[self.frame().base - 1];
                self.push(sv);
            }
            Op::Callee => {
                let sv = self.st.s[self.frame().base - 2];
                self.push(sv);
            }

            Op::NewCell(i) => {
                let vm = self.v_vm;
                let c = self.call(
                    helpers::new_cell as *const () as usize,
                    &[I64],
                    Some(I64),
                    &[vm],
                );
                let at = self.local(i);
                self.set(at, Sv::word(c));
                self.st.cells.retain(|(k, _)| *k != local_key(at));
            }
            Op::GetCell(i) | Op::GetCellChk(i, _) => {
                let at = self.local(i);
                let sv = self.read_cell(Place::Local(at));
                if matches!(op, Op::GetCellChk(..)) && !self.bound(sv) {
                    return self.leave();
                }
                self.push(sv);
            }
            Op::GetUpval(i) | Op::GetUpvalChk(i, _) => {
                let sv = self.read_cell(Place::Up(i));
                if matches!(op, Op::GetUpvalChk(..)) && !self.bound(sv) {
                    return self.leave();
                }
                self.push(sv);
            }
            Op::SetCell(i) => {
                let at = self.local(i);
                self.write_cell(Place::Local(at));
            }
            Op::SetUpval(i) => self.write_cell(Place::Up(i)),
            Op::GetGlobal(g) => {
                let v = Slot::pack(self.vm.globals[g as usize]);
                if v.is_uninit() {
                    return self.leave();
                }
                if let Some(id) = v.obj() {
                    self.vm.jit.pinned.insert(id);
                }
                self.push(Sv::constant(v));
            }

            Op::GetProp(a, _) => {
                let at = self.top(0);
                return match self.get_prop(at, a) {
                    Some(r) => self.replace(1, r),
                    None => self.leave(),
                };
            }
            Op::GetPropLocal(p, a) => {
                let at = self.local(p & 0xffff);
                match self.get_prop(at, a) {
                    Some(r) => self.push(r),
                    None => return self.leave(),
                }
            }
            Op::GetMethod(a, _) => {
                let at = self.top(0);
                let Some(f) = self.get_method(at, a) else {
                    return self.leave();
                };
                let o = self.st.s[at];
                self.drop(1);
                self.push(f);
                self.push(o);
            }
            Op::SetProp(a, _) => {
                let (o, v) = (self.top(1), self.top(0));
                if !self.set_prop(o, a, v) {
                    return self.leave();
                }
                let v = self.st.s[v];
                return self.replace(2, v);
            }
            Op::GetElem => {
                let (o, k) = (self.top(1), self.top(0));
                return match self.get_elem(o, k, 0) {
                    Some(r) => self.replace(2, r),
                    None => self.leave(),
                };
            }
            Op::GetElemLocalOff(off, o, k) => {
                let (o, k) = (self.local(o), self.local(k));
                match self.get_elem(o, k, off) {
                    Some(r) => self.push(r),
                    None => return self.leave(),
                }
            }
            Op::SetElem | Op::SetElemDrop => {
                let (o, k, v) = (self.top(2), self.top(1), self.top(0));
                if !self.set_elem(o, k, 0, v) {
                    return self.leave();
                }
                let v = self.st.s[v];
                self.drop(3);
                if op == Op::SetElem {
                    self.push(v);
                }
            }
            Op::SetElemLocalOff(off, o, k) => {
                let (o, k, v) = (self.local(o), self.local(k), self.top(0));
                if !self.set_elem(o, k, off, v) {
                    return self.leave();
                }
                self.drop(1);
            }
            Op::PrepElemLocalOff(off, o, k) => {
                let (o, k) = (self.local(o), self.local(k));
                let Some(n) = self.number(k) else {
                    return self.leave();
                };
                let known = matches!(self.st.s[o].ty, Ty::Typed(_))
                    || {
                        match self.object(o) {
                            Some((_, t, _)) => {
                                t == tag(&Kind::Ordinary)
                                    || t == tag(&Kind::Array(Vec::new()))
                                    || matches!(
                                        self.st.s[o].sample().and_then(|s| s.obj()),
                                        Some(id) if matches!(self.vm.heap[id as usize].kind, Kind::Bytes(_))
                                    )
                            }
                            None => false,
                        }
                    };
                if !known {
                    return self.leave();
                }
                let n = if off == 0 {
                    n
                } else {
                    self.arith(Arith::Add, n, small(off as i32))
                };
                let o = self.st.s[o];
                self.push(o);
                self.push(n);
            }
            Op::WriteKey => {
                // An object's number is its key as it is.
                let (o, k) = (self.top(1), self.top(0));
                if self.number(k).is_none() {
                    return self.leave();
                }
                self.settle_object(o);
                let kind = self.st.s[o].sample().and_then(|s| s.obj());
                let known = kind.is_some_and(|id| {
                    matches!(
                        self.vm.heap[id as usize].kind,
                        Kind::Ordinary | Kind::Array(_) | Kind::Bytes(_)
                    )
                });
                let typed = matches!(self.st.s[o].ty, Ty::Typed(_));
                if !typed && (!known || self.object(o).is_none()) {
                    return self.leave();
                }
            }
            Op::PushCatch(t) | Op::PushFinally(t) => {
                let sp = (self.st.s.len() - self.frame().base) as u32;
                let f = self.st.path.last_mut().expect("a frame");
                f.handlers.push(Handler { pc: t, sp });
            }
            Op::PopTry => {
                self.st.path.last_mut().expect("a frame").handlers.pop();
            }
            Op::Typeof => {
                let v = self.st.s[self.top(0)];
                let (vm, w) = (self.v_vm, self.boxed(v));
                let r = self.call(
                    helpers::type_of as *const () as usize,
                    &[I64; 2],
                    Some(I64),
                    &[vm, w],
                );
                return self.replace(1, Sv::word(r));
            }
            Op::ToStr => {
                let v = self.st.s[self.top(0)];
                let (vm, w) = (self.v_vm, self.boxed(v));
                let r = self.ask(helpers::to_str as *const () as usize, &[I64; 2], &[vm, w]);
                return self.replace(1, Sv::word(r));
            }
            Op::Concat(n) => {
                let n = n as usize;
                let from = self.st.s.len() - n;
                let at = self.spill(from, n);
                let (vm, len) = (self.v_vm, self.word_const(n as u64));
                let r = self.ask(
                    helpers::concat as *const () as usize,
                    &[I64; 3],
                    &[vm, at, len],
                );
                return self.replace(n, Sv::word(r));
            }
            Op::DestructProp(a) => {
                // A promise is asked about separately; anything else reads as a member does.
                let at = self.top(0);
                let plain = self.st.s[at]
                    .sample()
                    .and_then(|s| s.obj())
                    .is_some_and(|id| {
                        matches!(
                            self.vm.heap[id as usize].kind,
                            Kind::Ordinary | Kind::Array(_)
                        )
                    });
                if !plain || self.object(at).is_none() {
                    return self.leave();
                }
                return match self.get_prop(at, a) {
                    Some(r) => self.replace(1, r),
                    None => self.leave(),
                };
            }

            Op::NewArray(n) => {
                let n = n as usize;
                let from = self.st.s.len() - n;
                let at = self.spill(from, n);
                let (vm, len) = (self.v_vm, self.word_const(n as u64));
                let r = self.ask(
                    helpers::new_array as *const () as usize,
                    &[I64; 3],
                    &[vm, at, len],
                );
                self.drop(n);
                self.push(Sv::word(r));
            }
            Op::NewObject(n) => {
                let (vm, n) = (self.v_vm, self.word_const(n as u64));
                let r = self.ask(
                    helpers::new_object as *const () as usize,
                    &[I64; 2],
                    &[vm, n],
                );
                self.push(Sv::word(r));
            }
            Op::DefineField(a) => {
                let (o, v) = (self.st.s[self.top(1)], self.st.s[self.top(0)]);
                let (vm, o, v) = (self.v_vm, self.boxed(o), self.boxed(v));
                let a = self.b.ins().iconst(I32, a as i64);
                self.call(
                    helpers::define_field as *const () as usize,
                    &[I64, I64, I32, I64],
                    None,
                    &[vm, o, a, v],
                );
                self.drop(1);
            }
            Op::ArrayPush => {
                let (o, v) = (self.st.s[self.top(1)], self.st.s[self.top(0)]);
                let (vm, o, v) = (self.v_vm, self.boxed(o), self.boxed(v));
                self.ask(
                    helpers::literal_push as *const () as usize,
                    &[I64; 3],
                    &[vm, o, v],
                );
                self.drop(1);
            }
            Op::Closure(idx) => return self.closure(idx),

            Op::AddI(k) | Op::SubI(k) | Op::MulI(k) | Op::DivI(k) => {
                let a = match op {
                    Op::AddI(_) => Arith::Add,
                    Op::SubI(_) => Arith::Sub,
                    Op::MulI(_) => Arith::Mul,
                    _ => Arith::Div,
                };
                return self.immediate(a, k);
            }
            Op::ArithI(a, k) => return self.immediate(a, k),
            Op::ArithLocals(a, x, y) => {
                let (x, y) = (self.local(x), self.local(y));
                match self.binary(a, x, y) {
                    Some(r) => self.push(r),
                    None => return self.leave(),
                }
            }
            Op::ArithLocalR(a, y) => {
                let (x, y) = (self.top(0), self.local(y));
                return match self.binary(a, x, y) {
                    Some(r) => self.replace(1, r),
                    None => self.leave(),
                };
            }
            Op::ArithLocalL(a, x) => {
                let (x, y) = (self.local(x), self.top(0));
                return match self.binary(a, x, y) {
                    Some(r) => self.replace(1, r),
                    None => self.leave(),
                };
            }
            Op::AddMulLocals(a, b, c)
            | Op::MulAddLocals(a, b, c)
            | Op::SubMulLocals(a, b, c)
            | Op::MulSubLocals(a, b, c) => {
                let at = [a as u32, b, c].map(|i| self.local(i));
                let (Some(a), Some(b), Some(c)) =
                    (self.number(at[0]), self.number(at[1]), self.number(at[2]))
                else {
                    return self.leave();
                };
                let r = match op {
                    Op::AddMulLocals(..) | Op::SubMulLocals(..) => {
                        let m = self.arith(Arith::Mul, b, c);
                        let add = matches!(op, Op::AddMulLocals(..));
                        self.arith(if add { Arith::Add } else { Arith::Sub }, a, m)
                    }
                    _ => {
                        let m = self.arith(Arith::Mul, a, b);
                        let add = matches!(op, Op::MulAddLocals(..));
                        self.arith(if add { Arith::Add } else { Arith::Sub }, m, c)
                    }
                };
                self.push(r);
            }
            Op::Dot2Locals(ab, cd) => {
                let at = [ab & 0xffff, ab >> 16, cd & 0xffff, cd >> 16].map(|i| self.local(i));
                let [Some(a), Some(b), Some(c), Some(d)] = at.map(|i| self.number(i)) else {
                    return self.leave();
                };
                let x = self.arith(Arith::Mul, a, b);
                let y = self.arith(Arith::Mul, c, d);
                let r = self.arith(Arith::Add, x, y);
                self.push(r);
            }
            Op::LocalStore(kind, x, y) => {
                let (dst, a) = (self.local(x & 0xffff), self.local(x >> 16));
                let r = match kind {
                    LOCAL_OP_GET_ELEM => {
                        let i = self.local(y & 0xffff);
                        self.get_elem(a, i, (y >> 16) as u8)
                    }
                    LOCAL_OP_ADD | LOCAL_OP_SUB | LOCAL_OP_MUL | LOCAL_OP_DIV => {
                        let op = match kind {
                            LOCAL_OP_ADD => Arith::Add,
                            LOCAL_OP_SUB => Arith::Sub,
                            LOCAL_OP_MUL => Arith::Mul,
                            _ => Arith::Div,
                        };
                        let b = self.local(y);
                        self.binary(op, a, b)
                    }
                    _ => {
                        let k = small(y as i32);
                        self.number(a).and_then(|a| {
                            Some(match kind {
                                LOCAL_OP_ADD_I => self.arith(Arith::Add, a, k),
                                LOCAL_OP_SUB_I => self.arith(Arith::Sub, a, k),
                                LOCAL_OP_SUB_IMM => self.arith(Arith::Sub, k, a),
                                LOCAL_OP_MUL_I => self.arith(Arith::Mul, a, k),
                                LOCAL_OP_DIV_I => self.arith(Arith::Div, a, k),
                                _ => return None,
                            })
                        })
                    }
                };
                match r {
                    Some(r) => self.set(dst, r),
                    None => return self.leave(),
                }
            }
            Op::AddLocal(i) => {
                let (at, v) = (self.local(i), self.top(0));
                let (Some(a), Some(b)) = (self.number(at), self.number(v)) else {
                    return self.leave();
                };
                let r = self.arith(Arith::Add, a, b);
                self.drop(1);
                self.set(at, r);
            }
            Op::AddLocalI(..) | Op::SubLocalI(..) | Op::IncLocal(_) | Op::DecLocal(_) => {
                let (i, k) = match op {
                    Op::AddLocalI(i, k) => (i, small(k)),
                    Op::SubLocalI(i, k) => (i, Sv::constant(Slot::num(-(k as f64)))),
                    Op::IncLocal(i) => (i, small(1)),
                    Op::DecLocal(i) => (i, small(-1)),
                    _ => unreachable!(),
                };
                let at = self.local(i);
                let Some(a) = self.number(at) else {
                    return self.leave();
                };
                let r = self.arith(Arith::Add, a, k);
                self.set(at, r);
            }
            Op::Pow => {
                let (i, j) = (self.top(1), self.top(0));
                let (Some(a), Some(b)) = (self.number(i), self.number(j)) else {
                    return self.leave();
                };
                let (x, y) = (self.as_num(a), self.as_num(b));
                let r = self.call(
                    helpers::pow as *const () as usize,
                    &[F64; 2],
                    Some(F64),
                    &[x, y],
                );
                return self.replace(2, Sv::num(r));
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => {
                let (i, j) = (self.top(1), self.top(0));
                let (Some(a), Some(b)) = (self.number(i), self.number(j)) else {
                    return self.leave();
                };
                let r = self.bits(op, a, b);
                return self.replace(2, r);
            }
            Op::BitNot => {
                let at = self.top(0);
                let Some(a) = self.number(at) else {
                    return self.leave();
                };
                let x = self.to_int32(a);
                let r = self.b.ins().bnot(x);
                return self.replace(1, Sv::int(r));
            }
            Op::Neg => {
                let at = self.top(0);
                let Some(a) = self.number(at) else {
                    return self.leave();
                };
                let r = match a.constant_bits() {
                    Some(k) => Sv::constant(Slot::num(-k.f())),
                    None => {
                        let x = self.as_num(a);
                        Sv::num(self.b.ins().fneg(x))
                    }
                };
                return self.replace(1, r);
            }
            Op::Inc | Op::Dec => {
                let at = self.top(0);
                let Some(a) = self.number(at) else {
                    return self.leave();
                };
                let r = self.arith(Arith::Add, a, small(if op == Op::Inc { 1 } else { -1 }));
                return self.replace(1, r);
            }
            Op::ToNumber | Op::ToNumeric => {
                let at = self.top(0);
                if self.number(at).is_none() {
                    return self.leave();
                }
            }
            Op::Not => {
                let at = self.top(0);
                let Some(t) = self.truth(at) else {
                    return self.leave();
                };
                let r = match t {
                    Truth::Known(b) => Sv::constant(Slot::bool(!b)),
                    Truth::Is(v) => Sv::bool(self.b.ins().bxor_imm_u(v, 1)),
                };
                return self.replace(1, r);
            }
            Op::Eq | Op::Ne => {
                let (i, j) = (self.top(1), self.top(0));
                let Some(r) = self.loose(i, j) else {
                    return self.leave();
                };
                let r = self.negated(r, op == Op::Ne);
                return self.replace(2, r);
            }
            Op::ToKey => {
                let at = self.top(0);
                if self.number(at).is_none() {
                    return self.leave();
                }
            }
            Op::RequireCoercible => {
                let at = self.top(0);
                if self.st.s[at].constant_bits().is_none() && self.object(at).is_none()
                    || self.st.s[at]
                        .constant_bits()
                        .is_some_and(|k| k.is_nullish())
                {
                    return self.leave();
                }
            }

            Op::Jump(t) => {
                if t <= pc {
                    self.tick();
                }
                self.go(t);
                return Flow::Stop;
            }
            Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                let at = self.top(0);
                let Some(c) = self.truth(at) else {
                    return self.leave();
                };
                let when = matches!(op, Op::JumpIfTrue(_));
                if t <= pc && when {
                    // A loop's test at its end: it steps when it goes round.
                    return self.jump_back(c, t);
                }
                self.drop(1);
                return self.jump(c, when, t);
            }
            Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                let at = self.top(0);
                let Some(c) = self.truth(at) else {
                    return self.leave();
                };
                let when = matches!(op, Op::JumpIfTrueKeep(_));
                return self.jump_keep(c, when, t);
            }
            Op::JumpIfNotNullishKeep(t) => {
                let at = self.top(0);
                let c = self.nullish(at);
                return self.jump_keep(c, false, t);
            }
            Op::JumpIfNotUndef(t) => {
                let sv = self.st.s[self.top(0)];
                let c = match sv.ty {
                    Ty::Const => Truth::Known(Slot(sv.k).is_undef()),
                    Ty::Word => Truth::Is(self.b.ins().icmp_imm_s(
                        IntCC::Equal,
                        sv.a,
                        Slot::UNDEF.0 as i64,
                    )),
                    _ => Truth::Known(false),
                };
                let Truth::Is(v) = c else {
                    return self.jump(c, false, t);
                };
                let (x, y) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(v, x, &[], y, &[]);
                let mut st = self.st.clone();
                for w in st.s.iter_mut().chain(st.cells.iter_mut().map(|c| &mut c.1)) {
                    if w.ty == Ty::Word && w.a == sv.a {
                        let clean = w.clean;
                        *w = Sv::constant(Slot::UNDEF);
                        w.clean = clean;
                    }
                }
                self.edge(x, st, pc + 1);
                let mut st = self.st.clone();
                for w in st.s.iter_mut().chain(st.cells.iter_mut().map(|c| &mut c.1)) {
                    if w.ty == Ty::Word && w.a == sv.a && w.k == Slot::UNDEF.0 {
                        w.seen = false;
                    }
                }
                self.edge(y, st, t);
                return Flow::Stop;
            }
            Op::OptChain(t) => {
                let at = self.top(0);
                let c = self.nullish(at);
                return self.optional(c, 1, t);
            }
            Op::OptCall(t) => {
                let at = self.top(1);
                let c = self.nullish(at);
                return self.optional(c, 2, t);
            }
            Op::JumpUnless(a, t) => {
                let (i, j) = (self.top(1), self.top(0));
                let Some(r) = self.binary(a, i, j) else {
                    return self.leave();
                };
                self.drop(2);
                return self.unless(r, t);
            }
            Op::JumpUnlessI(a, k, t) => {
                let at = self.top(0);
                let Some(r) = self.compare_small(a, at, k) else {
                    return self.leave();
                };
                self.drop(1);
                return self.unless(r, t);
            }
            Op::JumpIfFalseLtLocal(ab, t) | Op::JumpIfFalseLeLocal(ab, t) => {
                let (i, j) = (self.local(ab & 0xffff), self.local(ab >> 16));
                let a = if matches!(op, Op::JumpIfFalseLtLocal(..)) {
                    Arith::Lt
                } else {
                    Arith::Le
                };
                let Some(r) = self.binary(a, i, j) else {
                    return self.leave();
                };
                return self.unless(r, t);
            }
            Op::ForLoopLt(ab, t) | Op::ForLoopLe(ab, t) => {
                let (i, lim) = (self.local(ab & 0xffff), self.local(ab >> 16));
                let (Some(iv), Some(lv)) = (self.number(i), self.number(lim)) else {
                    return self.leave();
                };
                let next = self.arith(Arith::Add, iv, small(1));
                let a = if matches!(op, Op::ForLoopLt(..)) {
                    Arith::Lt
                } else {
                    Arith::Le
                };
                let c = self.arith(a, next, lv);
                self.tick();
                self.set(i, next);
                let c = truth_of(&c);
                return self.jump(c, true, t);
            }

            Op::Call(argc) => return self.call_op(argc as usize),
            Op::Return => return self.ret(),

            Op::GetIter(slot, _) => {
                let v = self.st.s[self.top(0)];
                let is_array = v.sample().is_none_or(|s| {
                    s.obj()
                        .is_some_and(|id| matches!(self.vm.heap[id as usize].kind, Kind::Array(_) | Kind::Bytes(_)))
                });
                if !is_array {
                    return self.leave();
                }
                let (vm, w) = (self.v_vm, self.boxed(v));
                let it = self.ask(
                    helpers::open_array as *const () as usize,
                    &[I64; 2],
                    &[vm, w],
                );
                self.drop(1);
                let at = self.local(slot);
                self.set(at, Sv::word(it));
                self.set(at + 1, Sv::constant(Slot::UNDEF));
            }
            Op::IterNext(slot, _) | Op::IterStep(slot) => {
                let at = self.local(slot);
                let (it, next) = (self.st.s[at], self.st.s[at + 1]);
                if it.constant_bits().is_some() {
                    return self.leave();
                }
                let (vm, w, n) = (self.v_vm, self.boxed(it), self.boxed(next));
                let r = self.ask(
                    helpers::step_array as *const () as usize,
                    &[I64; 3],
                    &[vm, w, n],
                );
                let done = self.b.ins().icmp_imm_s(IntCC::Equal, r, STEP_DONE as i64);
                let (x, y) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(done, x, &[], y, &[]);
                let mut ended = self.st.clone();
                ended.s[at] = Sv::constant(Slot::UNDEF);
                let to = match op {
                    Op::IterNext(_, exit) => exit,
                    _ => {
                        ended.s.push(Sv::constant(Slot::UNDEF));
                        pc + 1
                    }
                };
                self.edge(x, ended, to);
                let mut st = self.st.clone();
                st.s.push(Sv::word(r).sampled(self.element_sample(it, None)));
                self.edge(y, st, pc + 1);
                return Flow::Stop;
            }
            Op::IterClose(slot) | Op::IterCloseQuiet(slot) => {
                let at = self.local(slot);
                let it = self.st.s[at];
                if it.constant_bits() != Some(Slot::UNDEF) {
                    let (vm, w) = (self.v_vm, self.boxed(it));
                    self.ask(
                        helpers::close_array as *const () as usize,
                        &[I64; 2],
                        &[vm, w],
                    );
                }
                self.set(at, Sv::constant(Slot::UNDEF));
            }
            _ => return self.leave(),
        }
        Flow::Next
    }

    // Locals and cells.

    /// Pushes local `i`; `false` when it may hold a string being built, whose reader must be told.
    fn read_local(&mut self, i: u32) -> bool {
        let at = self.local(i);
        if self.st.s[at].ty == Ty::Word && self.cur().info.builder.has(i as usize) {
            if self.plain() || self.st.s[at].sample().is_some_and(|s| !s.is_num()) {
                let (vm, w) = (self.v_vm, self.st.s[at].a);
                self.call(
                    helpers::clear_builder as *const () as usize,
                    &[I64; 2],
                    None,
                    &[vm, w],
                );
            } else if self.number(at).is_none() {
                return false;
            }
        }
        self.push(self.st.s[at]);
        true
    }

    /// Checks that a binding has its value; `false` when it certainly has not.
    fn bound(&mut self, sv: Sv) -> bool {
        match sv.ty {
            Ty::Const => !Slot(sv.k).is_uninit(),
            Ty::Word => {
                let ok = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, sv.a, Slot::UNINIT.0 as i64);
                let e = self.exit_free();
                self.guard_to(ok, e);
                true
            }
            _ => true,
        }
    }

    /// Where a cell is: its key in `State::cells`, its number, and the number it had when compiling.
    fn cell(&mut self, p: Place) -> (u64, Value, Option<u32>) {
        match p {
            Place::Local(at) => {
                let sv = self.st.s[at];
                let c = self.boxed(sv);
                (local_key(at), c, sv.sample().map(|s| s.0 as u32))
            }
            Place::Known(c) => (c as u64, self.word_const(c as u64), Some(c)),
            Place::Up(i) => {
                let fr = self.frame();
                let (base, fixed) = (fr.base, fr.fixed);
                let now = fr.up.get(i as usize).copied();
                if fixed && let Some(c) = now {
                    return (c as u64, self.word_const(c as u64), Some(c));
                }
                // The callee's own upvalues.
                let callee = self.st.s[base - 2];
                let w = self.boxed(callee);
                let p = self.closure_address(w);
                let f = self.b.ins().load(I64, flags(), p, PAYLOAD);
                let at = offset_of!(Closure, upvals) as i32 + self.lay.arc_ptr;
                let ups = self.b.ins().load(I64, flags(), f, at);
                let c = self
                    .b
                    .ins()
                    .uload32(flags(), ups, self.lay.arc_data + i as i32 * 4);
                (1 << 41 | (base as u64) << 16 | i as u64, c, now)
            }
        }
    }

    /// The address of a closure whose word this is; it is known to be one of the program's.
    fn closure_address(&mut self, w: Value) -> Value {
        self.address(w)
    }

    fn cell_address(&mut self, c: Value) -> Value {
        let cells = self.load_vm(I64, offset_of!(Vm, cells) + self.lay.vec_ptr as usize);
        let at = self.b.ins().ishl_imm_u(c, 3);
        self.b.ins().iadd(cells, at)
    }

    fn read_cell(&mut self, p: Place) -> Sv {
        let key = match p {
            Place::Local(at) => local_key(at),
            Place::Up(i) => {
                let fr = self.frame();
                match fr.up.get(i as usize) {
                    Some(&c) if fr.fixed => c as u64,
                    _ => 1 << 41 | (fr.base as u64) << 16 | i as u64,
                }
            }
            Place::Known(c) => c as u64,
        };
        if let Some((_, sv)) = self.st.cells.iter().find(|c| c.0 == key) {
            return *sv;
        }
        let (key, c, now) = self.cell(p);
        let at = self.cell_address(c);
        let w = self.b.ins().load(I64, flags(), at, 0);
        let now = now
            .and_then(|c| self.vm.cells.get(c as usize).copied())
            .filter(|s| !s.is_uninit());
        let mut sv = Sv::word(w).sampled(now);
        // Another closure's variable is another object.
        sv.cell = key >> 40 == 0;
        self.st.cells.push((key, sv));
        sv
    }

    fn write_cell(&mut self, p: Place) {
        let v = self.st.s[self.top(0)];
        let w = self.boxed(v);
        let (key, c, _) = self.cell(p);
        let vm = self.v_vm;
        self.while_marking(|s| {
            s.call(
                helpers::cell_barrier as *const () as usize,
                &[I64; 2],
                None,
                &[vm, c],
            );
        });
        let at = self.cell_address(c);
        self.b.ins().store(flags(), w, at, 0);
        self.drop(1);
        // Another name may stand for the same cell.
        self.st.cells.retain(|(k, _)| k >> 62 != 0);
        let mut v = v;
        v.clean = false;
        v.cell = false;
        self.st.cells.push((key, v));
    }

    /// Emits `f` for when the collector is marking.
    fn while_marking(&mut self, f: impl FnOnce(&mut Self)) {
        let at = offset_of!(Vm, heap) + offset_of!(crate::collector::Heap, marking);
        let m = self.load_vm(I8, at);
        let (mark, on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(mark);
        self.b.ins().brif(m, mark, &[], on, &[]);
        self.b.switch_to_block(mark);
        f(self);
        self.b.ins().jump(on, &[]);
        self.b.switch_to_block(on);
    }

    fn closure(&mut self, idx: u32) -> Flow {
        let proto = self.vm.protos[idx as usize].clone();
        if proto.class != 0 || proto.is_async || proto.is_generator || proto.home {
            return self.leave();
        }
        let n = proto.meta.captures.len();
        let mut cells = Vec::with_capacity(n);
        for c in proto.meta.captures.iter() {
            let (_, v, _) = match *c {
                Capture::Cell(i) => {
                    let at = self.local(i);
                    self.cell(Place::Local(at))
                }
                Capture::Upval(i) => self.cell(Place::Up(i)),
            };
            cells.push(v);
        }
        let free = self.st.s.len();
        self.need = self.need.max(free + n + 16);
        for (i, c) in cells.into_iter().enumerate() {
            let at = (free + i) as i32 * 8 - 16;
            self.b.ins().store(flags(), c, self.v_base, at);
        }
        let at = self.slot_address(free);
        let this = if proto.is_arrow {
            self.st.s[self.frame().base - 1]
        } else {
            Sv::constant(Slot::UNDEF)
        };
        let this = self.boxed(this);
        let (vm, idx) = (self.v_vm, self.b.ins().iconst(I32, idx as i64));
        let n = self.word_const(n as u64);
        let r = self.ask(
            helpers::closure as *const () as usize,
            &[I64, I32, I64, I64, I64],
            &[vm, idx, this, at, n],
        );
        self.push(Sv::word(r));
        Flow::Next
    }

    fn slot_address(&mut self, at: usize) -> Value {
        self.b.ins().iadd_imm_s(self.v_base, at as i64 * 8 - 16)
    }

    /// Writes `n` values from slot `from` on to their slots, and gives the first's address.
    fn spill(&mut self, from: usize, n: usize) -> Value {
        for i in from..from + n {
            let sv = self.st.s[i];
            if !sv.clean {
                let w = self.boxed(sv);
                self.b
                    .ins()
                    .store(flags(), w, self.v_base, i as i32 * 8 - 16);
            }
        }
        self.slot_address(from)
    }

    // Numbers.

    /// `x op y` on numbers.
    pub(super) fn arith(&mut self, op: Arith, x: Sv, y: Sv) -> Sv {
        if let (Some(a), Some(b)) = (x.constant_bits(), y.constant_bits()) {
            let (a, b) = (a.f(), b.f());
            return Sv::constant(match op {
                Arith::Add => Slot::num(a + b),
                Arith::Sub => Slot::num(a - b),
                Arith::Mul => Slot::num(a * b),
                Arith::Div => Slot::num(a / b),
                Arith::Mod => Slot::num(crate::vm::js_rem(a, b)),
                Arith::Lt => Slot::bool(a < b),
                Arith::Le => Slot::bool(a <= b),
                Arith::Gt => Slot::bool(a > b),
                Arith::Ge => Slot::bool(a >= b),
                Arith::StrictEq => Slot::bool(a == b),
                Arith::StrictNe => Slot::bool(a != b),
            });
        }
        let ints = (x.ty == Ty::Int || x.const_int().is_some())
            && (y.ty == Ty::Int || y.const_int().is_some());
        if let Some(r) = self.compare(op, x, y, ints) {
            return Sv::bool(r);
        }
        if ints && !self.plain() {
            let (a, b) = (
                self.as_int(x).expect("whole"),
                self.as_int(y).expect("whole"),
            );
            match op {
                Arith::Add | Arith::Sub => {
                    let (r, over) = if op == Arith::Add {
                        self.b.ins().sadd_overflow(a, b)
                    } else {
                        self.b.ins().ssub_overflow(a, b)
                    };
                    self.guard_not(over);
                    return Sv::int(r);
                }
                Arith::Mul => {
                    let (r, over) = self.b.ins().smul_overflow(a, b);
                    self.guard_not(over);
                    // 0 times a negative number is -0.
                    let positive = |v: &Sv| v.const_int().is_some_and(|k| k > 0);
                    if !positive(&x) && !positive(&y) {
                        let zero = self.b.ins().icmp_imm_s(IntCC::Equal, r, 0);
                        let any = self.b.ins().bor(a, b);
                        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, any, 0);
                        let bad = self.b.ins().band(zero, neg);
                        self.guard_not(bad);
                    }
                    return Sv::int(r);
                }
                Arith::Mod if y.const_int().is_some_and(|k| k > 0) => {
                    let ok = self
                        .b
                        .ins()
                        .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, a, 0);
                    self.guard(ok);
                    return Sv::int(self.b.ins().urem(a, b));
                }
                _ => {}
            }
        }
        let (a, b) = (self.as_num(x), self.as_num(y));
        Sv::num(match op {
            Arith::Add => self.b.ins().fadd(a, b),
            Arith::Sub => self.b.ins().fsub(a, b),
            Arith::Mul => self.b.ins().fmul(a, b),
            Arith::Div => self.b.ins().fdiv(a, b),
            _ => self.call(
                helpers::rem as *const () as usize,
                &[F64; 2],
                Some(F64),
                &[a, b],
            ),
        })
    }

    /// A comparison of numbers, if `op` is one.
    fn compare(&mut self, op: Arith, x: Sv, y: Sv, ints: bool) -> Option<Value> {
        let (i, f) = match op {
            Arith::Lt => (IntCC::SignedLessThan, FloatCC::LessThan),
            Arith::Le => (IntCC::SignedLessThanOrEqual, FloatCC::LessThanOrEqual),
            Arith::Gt => (IntCC::SignedGreaterThan, FloatCC::GreaterThan),
            Arith::Ge => (IntCC::SignedGreaterThanOrEqual, FloatCC::GreaterThanOrEqual),
            Arith::StrictEq => (IntCC::Equal, FloatCC::Equal),
            Arith::StrictNe => (IntCC::NotEqual, FloatCC::NotEqual),
            _ => return None,
        };
        if ints {
            let (a, b) = (self.as_int(x)?, self.as_int(y)?);
            return Some(self.b.ins().icmp(i, a, b));
        }
        let (a, b) = (self.as_num(x), self.as_num(y));
        Some(self.b.ins().fcmp(f, a, b))
    }

    /// `local op k` or `<top> op k` with a small constant.
    fn compare_small(&mut self, op: Arith, at: usize, k: i32) -> Option<Sv> {
        if matches!(op, Arith::StrictEq | Arith::StrictNe) {
            let known = self.st.s[at].sample().is_none_or(|s| s.is_num());
            if !known || self.st.s[at].ty == Ty::Bool {
                self.push(small(k));
                let top = self.top(0);
                let r = self.strict(at, top);
                self.drop(1);
                return r.map(|r| self.negated(r, op == Arith::StrictNe));
            }
        }
        self.push(small(k));
        let top = self.top(0);
        let r = self.binary(op, at, top);
        self.drop(1);
        r
    }

    /// The number arithmetic makes of the value in slot `at`; `None` when it is a string or an object, or was.
    fn numeric(&mut self, at: usize) -> Option<Sv> {
        let sv = self.st.s[at];
        let of = |s: Slot| match s {
            Slot::UNDEF => Some(Slot::num(f64::NAN)),
            Slot::NULL | Slot::FALSE => Some(Slot::finite(0.0)),
            Slot::TRUE => Some(Slot::finite(1.0)),
            _ => None,
        };
        match sv.ty {
            Ty::Const if !Slot(sv.k).is_num() => of(Slot(sv.k)).map(Sv::constant),
            Ty::Bool => Some(Sv::int(self.b.ins().uextend(I32, sv.a))),
            Ty::Word if !self.plain() => {
                let Some(r) = sv.sample().and_then(of) else {
                    return self.number(at);
                };
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, sv.a, sv.k as i64);
                self.guard(ok);
                self.learn(at, Sv::constant(Slot(sv.k)));
                Some(Sv::constant(r))
            }
            _ => self.number(at),
        }
    }

    fn immediate(&mut self, op: Arith, k: i32) -> Flow {
        let at = self.top(0);
        if op == Arith::Add
            && self.st.s[at].ty != Ty::Int
            && self.st.s[at].ty != Ty::Num
            && self.st.s[at].sample().is_some_and(|s| s.is_str())
        {
            let r = self.join_strings(self.st.s[at], small(k));
            return self.replace(1, r);
        }
        match self.compare_small(op, at, k) {
            Some(r) => self.replace(1, r),
            None => self.leave(),
        }
    }

    /// `+` where a string is involved.
    fn join_strings(&mut self, a: Sv, b: Sv) -> Sv {
        let (vm, a, b) = (self.v_vm, self.boxed(a), self.boxed(b));
        let r = self.ask(helpers::add as *const () as usize, &[I64; 3], &[vm, a, b]);
        Sv::word(r)
    }

    /// `s[i] op s[j]`.
    fn binary(&mut self, op: Arith, i: usize, j: usize) -> Option<Sv> {
        let known_num = |v: &Sv| match v.ty {
            Ty::Int | Ty::Num => true,
            Ty::Const | Ty::Word => v.sample().is_none_or(|s| s.is_num()),
            _ => false,
        };
        let (a, b) = (self.st.s[i], self.st.s[j]);
        if !matches!(op, Arith::StrictEq | Arith::StrictNe) {
            if self.plain() && (a.ty == Ty::Word || b.ty == Ty::Word) {
                let (vm, x, y) = (self.v_vm, self.boxed(a), self.boxed(b));
                let k = self.b.ins().iconst(I32, op as u8 as i64);
                let r = self.ask(
                    helpers::arith as *const () as usize,
                    &[I64, I32, I64, I64],
                    &[vm, k, x, y],
                );
                return Some(
                    if matches!(op, Arith::Lt | Arith::Le | Arith::Gt | Arith::Ge) {
                        Sv::bool(
                            self.b
                                .ins()
                                .icmp_imm_s(IntCC::Equal, r, Slot::TRUE.0 as i64),
                        )
                    } else {
                        Sv::word(r)
                    },
                );
            }
            let primitive = |v: &Sv| {
                known_num(v)
                    || v.ty == Ty::Bool
                    || v.sample()
                        .is_some_and(|s| s.is_nullish() || s == Slot::TRUE || s == Slot::FALSE)
            };
            if primitive(&a) && primitive(&b) {
                let (a, b) = (self.numeric(i)?, self.numeric(j)?);
                return Some(self.arith(op, a, b));
            }
        }
        if !known_num(&a) || !known_num(&b) {
            return match op {
                Arith::Add => {
                    let ok = |v: &Sv| {
                        matches!(v.ty, Ty::Int | Ty::Num)
                            || v.sample().is_none_or(|s| s.is_num() || s.is_str())
                                && matches!(v.ty, Ty::Word | Ty::Const)
                    };
                    (ok(&a) && ok(&b)).then(|| self.join_strings(a, b))
                }
                Arith::StrictEq | Arith::StrictNe => {
                    let r = self.strict(i, j)?;
                    Some(self.negated(r, op == Arith::StrictNe))
                }
                _ => None,
            };
        }
        let (a, b) = (self.number(i)?, self.number(j)?);
        Some(self.arith(op, a, b))
    }

    fn negated(&mut self, r: Sv, not: bool) -> Sv {
        if !not {
            return r;
        }
        match r.constant_bits() {
            Some(k) => Sv::constant(Slot::bool(k == Slot::FALSE)),
            None => Sv::bool(self.b.ins().bxor_imm_u(r.a, 1)),
        }
    }

    /// `===`.
    fn strict(&mut self, i: usize, j: usize) -> Option<Sv> {
        let (a, b) = (self.st.s[i], self.st.s[j]);
        // Everything but numbers, strings and BigInts is equal only to the same word.
        let plain = |v: &Sv| match v.ty {
            Ty::Bool | Ty::Obj(_) | Ty::Typed(_) => true,
            Ty::Const => {
                let k = Slot(v.k);
                !k.is_num() && !k.is_str() && !k.is_big()
            }
            _ => false,
        };
        if let (Some(x), Some(y)) = (a.constant_bits(), b.constant_bits())
            && (plain(&a) || plain(&b))
        {
            return Some(Sv::constant(Slot::bool(x == y)));
        }
        if plain(&a) || plain(&b) {
            let (x, y) = (self.boxed(a), self.boxed(b));
            return Some(Sv::bool(self.b.ins().icmp(IntCC::Equal, x, y)));
        }
        let (vm, x, y) = (self.v_vm, self.boxed(a), self.boxed(b));
        let r = self.call(
            helpers::strict_eq as *const () as usize,
            &[I64; 3],
            Some(I64),
            &[vm, x, y],
        );
        Some(Sv::bool(self.b.ins().ireduce(I8, r)))
    }

    /// `==`, where one side is `null` or `undefined` or both are numbers.
    fn loose(&mut self, i: usize, j: usize) -> Option<Sv> {
        let nullish = |v: &Sv| v.constant_bits().is_some_and(|k| k.is_nullish());
        let (a, b) = (self.st.s[i], self.st.s[j]);
        if nullish(&a) || nullish(&b) {
            let other = if nullish(&a) { j } else { i };
            return Some(match self.nullish(other) {
                Truth::Known(k) => Sv::constant(Slot::bool(k)),
                Truth::Is(v) => Sv::bool(v),
            });
        }
        let (a, b) = (self.number(i)?, self.number(j)?);
        Some(self.arith(Arith::StrictEq, a, b))
    }

    fn nullish(&mut self, at: usize) -> Truth {
        let sv = self.st.s[at];
        match sv.ty {
            Ty::Const => Truth::Known(Slot(sv.k).is_nullish()),
            Ty::Word => {
                let x = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, sv.a, Slot::UNDEF.0 as i64);
                let y = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, sv.a, Slot::NULL.0 as i64);
                Truth::Is(self.b.ins().bor(x, y))
            }
            _ => Truth::Known(false),
        }
    }

    /// Whether the value counts as true.
    fn truth(&mut self, at: usize) -> Option<Truth> {
        let sv = self.st.s[at];
        Some(match sv.ty {
            Ty::Const => Truth::Known(self.vm.truthy(&Slot(sv.k).get())),
            Ty::Bool => Truth::Is(sv.a),
            Ty::Int => Truth::Is(self.b.ins().icmp_imm_s(IntCC::NotEqual, sv.a, 0)),
            Ty::Num => {
                let z = self.b.ins().f64const(0.0);
                Truth::Is(self.b.ins().fcmp(FloatCC::OrderedNotEqual, sv.a, z))
            }
            Ty::Obj(_) | Ty::Typed(_) => Truth::Known(true),
            Ty::Dead => return None,
            Ty::Word => {
                let s = sv.sample();
                if !self.plain() && s.is_some_and(|s| s.is_num()) {
                    self.number(at)?;
                    return self.truth(at);
                }
                if !self.plain() && s.is_none_or(|s| s == Slot::TRUE || s == Slot::FALSE) {
                    let x = self.b.ins().bxor_imm_u(sv.a, Slot::FALSE.0 as i64);
                    let ok = self
                        .b
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, x, 1);
                    self.guard(ok);
                    let v = self.b.ins().ireduce(I8, x);
                    self.learn(at, Sv::bool(v));
                    return Some(Truth::Is(v));
                }
                let vm = self.v_vm;
                let r = self.call(
                    helpers::truthy as *const () as usize,
                    &[I64; 2],
                    Some(I64),
                    &[vm, sv.a],
                );
                Truth::Is(self.b.ins().ireduce(I8, r))
            }
        })
    }

    /// ToInt32.
    fn to_int32(&mut self, x: Sv) -> Value {
        if let Some(v) = self.as_int(x) {
            return v;
        }
        if let Some(k) = x.constant_bits() {
            return self
                .b
                .ins()
                .iconst(I32, crate::value::to_int32(k.f()) as i64);
        }
        let i = self.b.ins().fcvt_to_sint_sat(I64, x.a);
        let r = self.b.ins().ireduce(I32, i);
        let size = self.b.ins().fabs(x.a);
        let end = self.b.ins().f64const(9_007_199_254_740_992.0);
        let ok = self.b.ins().fcmp(FloatCC::LessThan, size, end);
        let (slow, on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(slow);
        let out = self.b.append_block_param(on, I32);
        self.b.ins().brif(ok, on, &[BlockArg::Value(r)], slow, &[]);
        self.b.switch_to_block(slow);
        let r = self.call(
            helpers::to_int32 as *const () as usize,
            &[F64],
            Some(I32),
            &[x.a],
        );
        self.b.ins().jump(on, &[BlockArg::Value(r)]);
        self.b.switch_to_block(on);
        out
    }

    fn bits(&mut self, op: Op, a: Sv, b: Sv) -> Sv {
        let (x, y) = (self.to_int32(a), self.to_int32(b));
        let r = match op {
            Op::BitAnd => self.b.ins().band(x, y),
            Op::BitOr => self.b.ins().bor(x, y),
            Op::BitXor => self.b.ins().bxor(x, y),
            _ => {
                let n = self.b.ins().band_imm_u(y, 31);
                match op {
                    Op::Shl => self.b.ins().ishl(x, n),
                    Op::Shr => self.b.ins().sshr(x, n),
                    _ => {
                        let r = self.b.ins().ushr(x, n);
                        if b.const_int().is_some_and(|k| k & 31 != 0) {
                            return Sv::int(r);
                        }
                        return Sv::num(self.b.ins().fcvt_from_uint(F64, r));
                    }
                }
            }
        };
        Sv::int(r)
    }

    // Jumps.

    /// Jumps to `t` when `c` is `when`.
    fn jump(&mut self, c: Truth, when: bool, t: u32) -> Flow {
        let next = self.pc + 1;
        match c {
            Truth::Known(k) if k == when => self.go(t),
            Truth::Known(_) => return Flow::Next,
            Truth::Is(v) if when => self.branch(v, t, next),
            Truth::Is(v) => self.branch(v, next, t),
        }
        Flow::Stop
    }

    fn unless(&mut self, r: Sv, t: u32) -> Flow {
        let c = truth_of(&r);
        self.jump(c, false, t)
    }

    /// Jumps back to `t` when the top is true.
    fn jump_back(&mut self, c: Truth, t: u32) -> Flow {
        let round = match c {
            Truth::Known(false) => {
                self.drop(1);
                return Flow::Next;
            }
            Truth::Known(true) => None,
            Truth::Is(v) => Some(v),
        };
        if let Some(v) = round {
            let (x, y) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(v, x, &[], y, &[]);
            let mut st = self.st.clone();
            st.s.pop();
            let next = self.pc + 1;
            self.edge(y, st, next);
            self.b.switch_to_block(x);
        }
        self.tick();
        self.drop(1);
        self.go(t);
        Flow::Stop
    }

    /// Jumps to `t` with the top kept when `c` is `when`, and goes on without it otherwise.
    fn jump_keep(&mut self, c: Truth, when: bool, t: u32) -> Flow {
        let next = self.pc + 1;
        match c {
            Truth::Known(k) if k == when => self.go(t),
            Truth::Known(_) => {
                self.drop(1);
                return Flow::Next;
            }
            Truth::Is(v) => {
                let (x, y) = (self.b.create_block(), self.b.create_block());
                let (then, other) = if when { (x, y) } else { (y, x) };
                self.b.ins().brif(v, x, &[], y, &[]);
                let kept = self.st.clone();
                let mut rest = self.st.clone();
                rest.s.pop();
                self.edge(then, kept, t);
                self.edge(other, rest, next);
            }
        }
        Flow::Stop
    }

    /// Replaces the top `n` by `undefined` and jumps to `t` when `c`.
    fn optional(&mut self, c: Truth, n: usize, t: u32) -> Flow {
        let next = self.pc + 1;
        let mut none = self.st.clone();
        none.s.truncate(none.s.len() - n);
        none.s.push(Sv::constant(Slot::UNDEF));
        match c {
            Truth::Known(true) => {
                self.st = none;
                self.go(t);
            }
            Truth::Known(false) => return Flow::Next,
            Truth::Is(v) => {
                let (x, y) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(v, x, &[], y, &[]);
                self.edge(x, none, t);
                let st = self.st.clone();
                self.edge(y, st, next);
            }
        }
        Flow::Stop
    }

    // Objects.

    /// Takes an object read from a cell to be the same each time.
    fn settle_object(&mut self, at: usize) {
        if self.st.s[at].cell {
            self.same_object(at);
        }
    }

    fn vec_len(&mut self, p: Value) -> Value {
        let len = self
            .b
            .ins()
            .load(I64, flags(), p, PAYLOAD + self.lay.vec_len);
        self.b.ins().ireduce(I32, len)
    }

    /// What an element of the array, or of the array an iterator walks, was when compiling.
    fn element_sample(&self, of: Sv, i: Option<usize>) -> Option<Slot> {
        let id = of.sample()?.obj()?;
        let items = match &self.vm.heap[id as usize].kind {
            Kind::Array(items) => items,
            Kind::ArrayIter { target, .. } => match &self.vm.heap[*target as usize].kind {
                Kind::Array(items) => items,
                _ => return None,
            },
            _ => return None,
        };
        i.and_then(|i| items.get(i))
            .or_else(|| items.first())
            .copied()
            .filter(|s| !s.is_uninit())
    }

    fn get_elem(&mut self, o: usize, k: usize, off: u8) -> Option<Sv> {
        self.recall(o);
        self.settle_object(o);
        let key_now = self.st.s[k].sample();
        let n = match self.st.s[k].ty {
            Ty::Const | Ty::Word if key_now.is_some_and(|s| !s.is_num()) => None,
            _ => self.number(k),
        };
        let kind = self.st.s[o].sample().and_then(|s| s.obj()).map(|id| {
            match &self.vm.heap[id as usize].kind {
                Kind::Bytes(_) => 1,
                Kind::Array(_) => 2,
                _ => 0,
            }
        });
        let fast = !self.plain() && n.is_some() && matches!(kind, Some(1 | 2));
        if fast && let Some(n) = n {
            if kind == Some(1)
                && let Some((e, data, len)) = self.typed(o)
            {
                let i = self.element(n, off)?;
                let len = self.b.ins().ireduce(I32, len);
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
                self.guard(ok);
                return Some(self.load_typed(e, data, i));
            }
            if kind == Some(2)
                && let Some((p, _, _)) = self.object(o)
            {
                let i = self.element(n, off)?;
                let len = self.vec_len(p);
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
                self.guard(ok);
                let at = self.item_address(p, i);
                let w = self.b.ins().load(I64, flags(), at, 0);
                let hole = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, w, Slot::UNINIT.0 as i64);
                self.guard_not(hole);
                let now = key_now
                    .and_then(whole)
                    .and_then(|i| usize::try_from(i + off as i32).ok());
                let s = self.element_sample(self.st.s[o], now);
                return Some(Sv::word(w).sampled(s));
            }
        }
        if off != 0 && n.is_none() {
            return None;
        }
        let key = match n {
            Some(n) if off != 0 => self.arith(Arith::Add, n, small(off as i32)),
            Some(n) => n,
            None => self.st.s[k],
        };
        let o = self.st.s[o];
        let site = self.site(&o);
        let (vm, o, key) = (self.v_vm, self.boxed(o), self.boxed(key));
        let r = self.ask(
            helpers::get_elem as *const () as usize,
            &[I64; 4],
            &[vm, o, key, site],
        );
        Some(Sv::word(r))
    }

    /// The element index `n + off`.
    fn element(&mut self, n: Sv, off: u8) -> Option<Value> {
        let n = if off == 0 || n.constant_bits().is_some() {
            self.arith(Arith::Add, n, small(off as i32))
        } else {
            // An offset past the largest index is out of any array, as the wrapped sum is.
            let i = self.index(n)?;
            return Some(self.b.ins().iadd_imm_s(i, off as i64));
        };
        self.index(n)
    }

    fn item_address(&mut self, p: Value, i: Value) -> Value {
        let items = self
            .b
            .ins()
            .load(I64, flags(), p, PAYLOAD + self.lay.vec_ptr);
        let i = self.b.ins().uextend(I64, i);
        let i = self.b.ins().ishl_imm_u(i, 3);
        self.b.ins().iadd(items, i)
    }

    fn typed_address(&mut self, e: Elem, data: Value, i: Value) -> Value {
        let i = self.b.ins().uextend(I64, i);
        let i = self.b.ins().ishl_imm_u(i, e.size().trailing_zeros() as i64);
        self.b.ins().iadd(data, i)
    }

    fn load_typed(&mut self, e: Elem, data: Value, i: Value) -> Sv {
        let at = self.typed_address(e, data, i);
        // A view may start anywhere in its buffer.
        let f = MemFlagsData::new().with_notrap();
        match e {
            Elem::F64 => Sv::num(self.b.ins().load(F64, f, at, 0)),
            Elem::F32 => {
                let x = self.b.ins().load(F32, f, at, 0);
                Sv::num(self.b.ins().fpromote(F64, x))
            }
            Elem::I8 => Sv::int(self.b.ins().sload8(I32, f, at, 0)),
            Elem::I16 => Sv::int(self.b.ins().sload16(I32, f, at, 0)),
            Elem::U16 => Sv::int(self.b.ins().uload16(I32, f, at, 0)),
            Elem::I32 => Sv::int(self.b.ins().load(I32, f, at, 0)),
            Elem::U32 => {
                let x = self.b.ins().load(I32, f, at, 0);
                Sv::num(self.b.ins().fcvt_from_uint(F64, x))
            }
            _ => Sv::int(self.b.ins().uload8(I32, f, at, 0)),
        }
    }

    /// Whether the value in slot `at` is no object, checked if need be; `false` when it was one.
    fn no_object(&mut self, at: usize) -> bool {
        let sv = self.st.s[at];
        match sv.ty {
            Ty::Int | Ty::Num | Ty::Bool => true,
            Ty::Const => Slot(sv.k).obj().is_none(),
            Ty::Word => {
                if self.plain() || sv.sample().is_some_and(|s| s.obj().is_some()) {
                    return false;
                }
                if sv.sample().is_none_or(|s| s.is_num()) {
                    return self.number(at).is_some();
                }
                let t = self.b.ins().ushr_imm_u(sv.a, 48);
                let ok = self.b.ins().icmp_imm_u(
                    IntCC::NotEqual,
                    t,
                    (Slot::pack(crate::value::Value::Obj(0)).0 >> 48) as i64,
                );
                self.guard(ok);
                true
            }
            _ => false,
        }
    }

    fn set_elem(&mut self, o: usize, k: usize, off: u8, v: usize) -> bool {
        self.recall(o);
        self.settle_object(o);
        let Some(n) = self.number(k) else {
            return false;
        };
        let kind = self.st.s[o].sample().and_then(|s| s.obj()).map(|id| {
            match &self.vm.heap[id as usize].kind {
                Kind::Bytes(b) if b.elem != Elem::U8C => 1,
                Kind::Array(_) => 2,
                _ => 0,
            }
        });
        if !self.plain() && kind == Some(1) {
            if let Some((e, data, len)) = self.typed(o) {
                let Some(x) = self.number(v) else {
                    return false;
                };
                let Some(i) = self.element(n, off) else {
                    return false;
                };
                let len = self.b.ins().ireduce(I32, len);
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
                self.guard(ok);
                self.store_typed(e, data, i, x);
                return true;
            }
        } else if !self.plain() && kind == Some(2) && self.no_object(v) {
            if let Some((p, _, _)) = self.object(o) {
                let Some(i) = self.element(n, off) else {
                    return false;
                };
                let f = self
                    .b
                    .ins()
                    .load(I8, flags(), p, offset_of!(Obj, flags) as i32);
                let ok = self.b.ins().icmp_imm_u(IntCC::Equal, f, 0);
                self.guard(ok);
                let len = self.vec_len(p);
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
                self.guard(ok);
                let at = self.item_address(p, i);
                let old = self.b.ins().load(I64, flags(), at, 0);
                let hole = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, old, Slot::UNINIT.0 as i64);
                self.guard_not(hole);
                self.object_barrier(o);
                let w = self.boxed(self.st.s[v]);
                self.b.ins().store(flags(), w, at, 0);
                return true;
            }
        }
        let key = if off == 0 {
            n
        } else {
            self.arith(Arith::Add, n, small(off as i32))
        };
        let (o, v) = (self.st.s[o], self.st.s[v]);
        let site = self.site(&o);
        let (vm, o, key, v) = (self.v_vm, self.boxed(o), self.boxed(key), self.boxed(v));
        self.ask(
            helpers::set_elem as *const () as usize,
            &[I64; 5],
            &[vm, o, key, v, site],
        );
        true
    }

    fn object_barrier(&mut self, o: usize) {
        let (vm, w) = (self.v_vm, self.st.s[o]);
        self.while_marking(|s| {
            let w = s.boxed(w);
            s.call(
                helpers::object_barrier as *const () as usize,
                &[I64; 2],
                None,
                &[vm, w],
            );
        });
    }

    fn store_typed(&mut self, e: Elem, data: Value, i: Value, x: Sv) {
        let at = self.typed_address(e, data, i);
        let f = MemFlagsData::new().with_notrap();
        match e {
            Elem::F64 => {
                let w = self.boxed(x);
                self.b.ins().store(f, w, at, 0);
            }
            Elem::F32 => {
                let v = self.as_num(x);
                let v = self.b.ins().fdemote(F32, v);
                let nan = self.b.ins().fcmp(FloatCC::Unordered, v, v);
                let q = self.b.ins().f32const(f32::NAN);
                let v = self.b.ins().select(nan, q, v);
                self.b.ins().store(f, v, at, 0);
            }
            _ => {
                let v = self.to_int32(x);
                match e.size() {
                    1 => self.b.ins().istore8(f, v, at, 0),
                    2 => self.b.ins().istore16(f, v, at, 0),
                    _ => self.b.ins().store(f, v, at, 0),
                };
            }
        }
    }

    /// `builtin`, whose answer the code may keep: a write to an object it depends on drops the code.
    fn kept_builtin(&mut self, id: Id, key: Atom) -> Option<Option<Slot>> {
        let found = self.builtin(id, key)?;
        let mut at = Some(id);
        while let Some(i) = at {
            self.vm.heap.assume_base(i as usize);
            let o = &self.vm.heap[i as usize];
            if o.props.find(key, &self.vm.shapes).is_some() {
                break;
            }
            at = o.proto();
        }
        Some(found)
    }

    /// A data property of one of the fresh runtime's objects or its prototypes there, none of which was seen to
    /// change. `Some(None)`: there is none.
    fn builtin(&self, id: Id, key: Atom) -> Option<Option<Slot>> {
        let mut at = id;
        loop {
            if at as usize >= self.vm.heap.base_len() || self.vm.heap.base_changes(at as usize) {
                return None;
            }
            let o = &self.vm.heap[at as usize];
            if !self.vm.ic_plain(o, key) {
                return None;
            }
            if let Some(i) = o.props.find(key, &self.vm.shapes) {
                let (_, s, flags) = o
                    .props
                    .iter(&self.vm.shapes)
                    .nth(i)
                    .map(|p| (p.key, p.slot(), p.flags))?;
                let data = flags & (ACCESSOR | PENDING_STACK) == 0 && !s.is_uninit();
                return data.then_some(Some(s));
            }
            match o.proto() {
                Some(p) => at = p,
                None => return Some(None),
            }
        }
    }

    /// Reads a property that stays as it is while its object lives: a frozen one, or a module's export, whose getter
    /// only reads the exported variable.
    fn fixed_prop(&mut self, at: usize, key: Atom) -> Option<Sv> {
        let sv = self.st.s[at];
        let id = sv.sample()?.obj()?;
        let o = &self.vm.heap[id as usize];
        if !matches!(o.kind, Kind::Ordinary) {
            return None;
        }
        let i = o.props.find(key, &self.vm.shapes)?;
        let p = o.props.iter(&self.vm.shapes).nth(i)?;
        if p.flags & (FIXED | PENDING_STACK) != FIXED {
            return None;
        }
        if p.flags & ACCESSOR == 0 {
            let v = p.slot();
            if p.flags & WRITABLE != 0 || v.is_uninit() || !(sv.cell || sv.ty == Ty::Const) {
                return None;
            }
            self.same_object(at)?;
            if let Some(o) = v.obj() {
                self.vm.jit.pinned.insert(o);
            }
            return Some(Sv::constant(v));
        }
        let crate::value::Value::Obj(g) = self.vm.pair(p.value()).get else {
            return None;
        };
        let Kind::Closure(c) = &self.vm.heap[g as usize].kind else {
            return None;
        };
        if c.proto.is_async
            || c.proto.is_generator
            || !matches!(c.proto.code.get(1), Some(Op::Return))
        {
            return None;
        }
        match c.proto.code[0] {
            Op::Int(k) => {
                self.same_object(at)?;
                Some(small(k))
            }
            Op::Const(k) => {
                let v = self.vm.consts[k as usize];
                self.same_object(at)?;
                Some(Sv::constant(v))
            }
            Op::GetUpval(k) | Op::GetUpvalChk(k, _) => {
                let cell = *c.upvals.get(k as usize)?;
                self.same_object(at)?;
                let v = self.read_cell(Place::Known(cell));
                self.bound(v).then_some(v)
            }
            _ => None,
        }
    }

    fn get_prop(&mut self, at: usize, key: Atom) -> Option<Sv> {
        self.recall(at);
        if let Some(r) = self.fixed_prop(at, key) {
            return Some(r);
        }
        self.settle_object(at);
        let sv = self.st.s[at];
        let now = sv.sample().and_then(|s| s.obj());
        if sv.ty == Ty::Const
            && let Some(id) = now
            && (id as usize) < self.vm.heap.base_len()
        {
            return match self.kept_builtin(id, key) {
                Some(s) => Some(Sv::constant(s.unwrap_or(Slot::UNDEF))),
                None => self.ask_prop(sv, key),
            };
        }
        if !self.plain()
            && let Some(id) = now
        {
            if key == self.vm.names.length
                && matches!(self.vm.heap[id as usize].kind, Kind::Array(_))
                && self.vm.heap[id as usize].flags & SPARSE == 0
                && let Some((p, _, _)) = self.object(at)
            {
                let f = self
                    .b
                    .ins()
                    .load(I8, flags(), p, offset_of!(Obj, flags) as i32);
                let f = self.b.ins().band_imm_u(f, SPARSE as i64);
                let ok = self.b.ins().icmp_imm_u(IntCC::Equal, f, 0);
                self.guard(ok);
                return Some(Sv::int(self.vec_len(p)));
            }
            if let Some(r) = self.own_or_builtin(at, id, key) {
                return Some(r);
            }
        }
        if !matches!(sv.ty, Ty::Word | Ty::Obj(_) | Ty::Typed(_) | Ty::Const) {
            return None;
        }
        self.ask_prop(sv, key)
    }

    fn ask_prop(&mut self, o: Sv, key: Atom) -> Option<Sv> {
        let site = self.site(&o);
        let (vm, o) = (self.v_vm, self.boxed(o));
        let key = self.b.ins().iconst(I32, key as i64);
        let r = self.ask(
            helpers::get_prop as *const () as usize,
            &[I64, I64, I32, I64],
            &[vm, o, key, site],
        );
        Some(Sv::word(r))
    }

    /// Reads `key` where object `id` had it when compiling: at its place in the object's shape, or as a constant of the
    /// built-in prototype it inherits.
    fn own_or_builtin(&mut self, at: usize, id: Id, key: Atom) -> Option<Sv> {
        let o = &self.vm.heap[id as usize];
        if !self.vm.ic_plain(o, key)
            || !matches!(
                o.kind,
                Kind::Ordinary | Kind::Array(_) | Kind::Map(_) | Kind::Set(_)
            )
        {
            return None;
        }
        let shape = o.props.shape_id();
        let found = o.props.find(key, &self.vm.shapes);
        let inline = match &o.props {
            Props::Inline1 { key, .. } => Some(*key),
            _ => None,
        };
        if shape.is_none() && inline.is_none() && !matches!(o.props, Props::Empty) {
            return None;
        }
        let (proto, parent) = (o.proto, o.proto());
        let now = found.and_then(|i| {
            o.props
                .iter(&self.vm.shapes)
                .nth(i)
                .map(|p| (p.slot(), p.flags))
        });
        let inherited = if found.is_none() {
            Some(match parent {
                Some(p) => self.kept_builtin(p, key)?.unwrap_or(Slot::UNDEF),
                None => Slot::UNDEF,
            })
        } else {
            None
        };
        let (p, _, _) = self.object(at)?;
        self.props_guard(p, id);
        if let Some(s) = shape {
            let v = self.b.ins().load(I32, flags(), p, PROPS + 4);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, v, s.0 as i64);
            self.guard(ok);
        } else if let Some(k) = inline {
            let v = self.b.ins().load(I32, flags(), p, PROPS + 4);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, v, k as i64);
            self.guard(ok);
        }
        if let Some(s) = inherited {
            let v = self
                .b
                .ins()
                .load(I32, flags(), p, offset_of!(Obj, proto) as i32);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, v, proto as i64);
            self.guard(ok);
            return Some(Sv::constant(s));
        }
        let (now, f) = now?;
        let w = if shape.is_some() {
            let values = self.b.ins().load(I64, flags(), p, PROPS + 8);
            self.b.ins().load(I64, flags(), values, found? as i32 * 8)
        } else {
            if f & (ACCESSOR | PENDING_STACK) != 0 {
                return None;
            }
            let v = self.b.ins().load(I8, flags(), p, PROPS + 1);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, v, f as i64);
            self.guard(ok);
            let w = self.b.ins().load(I64, flags(), p, PROPS + 8);
            let hole = self
                .b
                .ins()
                .icmp_imm_s(IntCC::Equal, w, Slot::UNINIT.0 as i64);
            self.guard_not(hole);
            w
        };
        Some(Sv::word(w).sampled(Some(now)))
    }

    fn get_method(&mut self, at: usize, key: Atom) -> Option<Sv> {
        let sv = self.st.s[at];
        if sv.sample().is_some_and(|s| s.is_str())
            && matches!(sv.ty, Ty::Word | Ty::Const)
            && key != self.vm.names.length
            && self.vm.atoms.index(key).is_none()
            && !self.plain()
            && let Some(Some(f)) = self.kept_builtin(self.vm.realm.string_proto, key)
        {
            if sv.ty == Ty::Word {
                let t = self.b.ins().ushr_imm_u(sv.a, 48);
                let str_tag = (sv.k >> 48) as i64;
                let ok = self.b.ins().icmp_imm_u(IntCC::Equal, t, str_tag);
                self.guard(ok);
            }
            return Some(Sv::constant(f));
        }
        self.get_prop(at, key)
    }

    fn set_prop(&mut self, at: usize, key: Atom, v: usize) -> bool {
        self.recall(at);
        self.settle_object(at);
        let now = self.st.s[at].sample().and_then(|s| s.obj());
        if !self.plain()
            && let Some(id) = now
            && matches!(self.vm.heap[id as usize].kind, Kind::Ordinary)
            && let Some(shape) = self.vm.heap[id as usize].props.shape_id()
            && let Some(i) = self.vm.shapes.find(shape, key)
            && self
                .vm
                .shapes
                .slot(shape, i)
                .is_some_and(|(_, f)| f & WRITABLE != 0)
            && self.no_object(v)
            && let Some((p, _, _)) = self.object(at)
        {
            self.props_guard(p, id);
            let now = self.b.ins().load(I32, flags(), p, PROPS + 4);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, now, shape.0 as i64);
            self.guard(ok);
            let f = self
                .b
                .ins()
                .load(I8, flags(), p, offset_of!(Obj, flags) as i32);
            let f = self.b.ins().band_imm_u(f, (FROZEN | SPARSE) as i64);
            let ok = self.b.ins().icmp_imm_u(IntCC::Equal, f, 0);
            self.guard(ok);
            self.object_barrier(at);
            let w = self.boxed(self.st.s[v]);
            let values = self.b.ins().load(I64, flags(), p, PROPS + 8);
            self.b.ins().store(flags(), w, values, i as i32 * 8);
            return true;
        }
        let (o, v) = (self.st.s[at], self.st.s[v]);
        let site = self.site(&o);
        let (vm, o, v) = (self.v_vm, self.boxed(o), self.boxed(v));
        let key = self.b.ins().iconst(I32, key as i64);
        self.ask(
            helpers::set_prop as *const () as usize,
            &[I64, I64, I32, I64, I64],
            &[vm, o, key, v, site],
        );
        true
    }

    // Calls.

    fn call_op(&mut self, argc: usize) -> Flow {
        let f = self.st.s.len() - argc - 2;
        self.recall(f);
        let Some(id) = self.same_object(f) else {
            return self.call_any(f, argc);
        };
        let (proto, upvals, this) = match &self.vm.heap[id as usize].kind {
            Kind::Closure(c) => (c.proto.clone(), c.upvals.clone(), c.this),
            Kind::Native { .. } => return self.call_native(id, f, argc),
            _ => return self.leave(),
        };
        if !callable(&proto) {
            return self.leave();
        }
        if proto.is_arrow {
            if let Some(o) = this.obj() {
                self.vm.jit.pinned.insert(o);
            }
            self.set(f + 1, Sv::constant(this));
        }
        let i = self.fun(&proto);
        let nested = self.st.path.iter().any(|p| p.f == i);
        let fun = &self.fns[i];
        if proto.code.len() <= self.size.inline
            && self.st.path.len() < NESTED
            && !nested
            && fun.info.heads.is_empty()
            && fun.info.simple()
        {
            // What the caller does not read after the call need not be kept.
            let ret = self.pc + 1;
            let (base, info) = (self.frame().base, self.cur().info.clone());
            for l in 0..self.cur().proto.nlocals as usize {
                if !info.is_live(ret as usize, l) {
                    self.st.s[base + l].ty = Ty::Dead;
                    self.st.s[base + l].clean = false;
                }
            }
            let (np, nl) = (proto.nparams as usize, proto.nlocals as usize);
            self.st.s.truncate(f + 2 + argc.min(np));
            self.st.s.resize(f + 2 + nl, Sv::constant(Slot::UNDEF));
            self.st.path.last_mut().expect("a frame").ret = ret;
            self.st.path.push(Fr {
                f: i,
                base: f + 2,
                ret: 0,
                argc: argc as u32,
                up: upvals,
                fixed: true,
                handlers: Vec::new(),
            });
            return Flow::Enter;
        }
        let cell = self.vm.jit.call_cell(&proto, &upvals);
        // Boxed and kept as long as the code.
        if unsafe { (*cell).dead() } {
            return self.leave();
        }
        let cell = self.word_const(cell as u64);
        for a in argc..proto.nparams as usize {
            let at = (f + 2 + a) as i32 * 8 - 16;
            let u = self.word_const(Slot::UNDEF.0);
            self.b.ins().store(flags(), u, self.v_base, at);
        }
        self.spill(f, 2 + argc.min(proto.nparams as usize));
        self.need = self.need.max(f + 2 + proto.nparams as usize + 16);
        self.call_unit(cell, f, argc)
    }

    /// Calls the unit of `cell`, whose callee, receiver and arguments are in memory from slot `f` on.
    fn call_unit(&mut self, cell: Value, f: usize, argc: usize) -> Flow {
        let before = self.spend_call();
        let code = self
            .b
            .ins()
            .load(I64, flags(), cell, offset_of!(Cell, code) as i32);
        let base = self.slot_address(f + 2);
        let depth = self
            .b
            .ins()
            .iadd_imm_s(self.v_depth, -(self.st.path.len() as i64));
        let sig = self.unit_sig();
        let vm = self.v_vm;
        let call = self
            .b
            .ins()
            .call_indirect(sig, code, &[vm, base, depth, cell]);
        let r = self.b.inst_results(call)[0];
        let odd = self
            .b
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThan, r, Slot::TOMBSTONE.0 as i64);
        let (cold, on, undo) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(cold);
        self.b.set_cold_block(undo);
        self.b.ins().brif(odd, cold, &[], on, &[]);
        self.b.switch_to_block(cold);
        let left = self.b.ins().icmp_imm_s(IntCC::Equal, r, LEFT as i64);
        let below = self.exit_below(f, argc as u32);
        self.b.ins().brif(left, below, &[], undo, &[]);
        self.b.switch_to_block(undo);
        self.unspend(before);
        let e = self.exit();
        self.b.ins().jump(e, &[]);
        self.b.switch_to_block(on);
        self.st.s.truncate(f);
        self.st.cells.retain(|(k, _)| k >> 62 != 0);
        self.push(Sv::word(r));
        Flow::Next
    }

    /// A call of whatever is there.
    fn call_any(&mut self, f: usize, argc: usize) -> Flow {
        let at = self.spill(f, 2 + argc);
        // The callee's parameters beyond the arguments are filled in too.
        self.need = self.need.max(f + 2 + argc + 256);
        let callee = self.st.s[f];
        let site = self.site(&callee);
        let (vm, n) = (self.v_vm, self.word_const(argc as u64));
        let cell = self.call(
            helpers::callee as *const () as usize,
            &[I64; 4],
            Some(I64),
            &[vm, at, n, site],
        );
        let e = self.exit_free();
        self.guard_to(cell, e);
        self.call_unit(cell, f, argc)
    }

    fn ret(&mut self) -> Flow {
        let v = self.st.s[self.top(0)];
        if self.st.path.len() == 1 {
            let p = &self.cur().proto;
            if p.is_async || p.is_program {
                return self.leave();
            }
            let w = self.boxed(v);
            self.b.ins().return_(&[w]);
            return Flow::Stop;
        }
        let fr = self.st.path.pop().expect("a frame");
        self.st.s.truncate(fr.base - 2);
        // Names of cells by a slot of the frame that is gone.
        self.st
            .cells
            .retain(|(k, _)| k >> 40 & 3 == 0 || k >> 62 != 0);
        self.push(v);
        let ret = self.frame().ret;
        self.go(ret);
        Flow::Stop
    }

    fn call_native(&mut self, id: Id, f: usize, argc: usize) -> Flow {
        let Kind::Native { f: code, fast, .. } = self.vm.heap[id as usize].kind else {
            return self.leave();
        };
        let args = f + 2;
        if let Some(r) = self.math(id, code as usize, fast, args, argc) {
            self.drop(argc + 2);
            self.push(r);
            return Flow::Next;
        }
        if self.failed {
            return Flow::Stop;
        }
        if argc >= 1 && Some(Some(Slot::pack(crate::value::Value::Obj(id)))) == self.array_push() {
            let recv = self.st.s[f + 1];
            let at = self.spill(args, argc);
            let (vm, o, n) = (self.v_vm, self.boxed(recv), self.word_const(argc as u64));
            let r = self.ask(
                helpers::array_push as *const () as usize,
                &[I64; 4],
                &[vm, o, at, n],
            );
            self.drop(argc + 2);
            self.push(Sv::word(r));
            return Flow::Next;
        }
        if !pure_native(self.vm, id) {
            return self.leave();
        }
        let at = self.spill(f + 1, argc + 1);
        let (vm, callee, n) = (
            self.v_vm,
            self.word_const(Slot::pack(crate::value::Value::Obj(id)).0),
            self.word_const(argc as u64),
        );
        let r = self.ask(
            helpers::call_native as *const () as usize,
            &[I64; 4],
            &[vm, callee, at, n],
        );
        self.drop(argc + 2);
        self.push(Sv::word(r));
        Flow::Next
    }

    fn array_push(&self) -> Option<Option<Slot>> {
        let key = self.vm.atoms.lookup("push")?;
        self.builtin(self.vm.realm.array_proto, key)
    }

    /// A `Math` function of numbers.
    fn math(
        &mut self,
        id: Id,
        code: usize,
        fast: FastMath,
        args: usize,
        argc: usize,
    ) -> Option<Sv> {
        if argc == 0 || argc > 3 {
            return None;
        }
        let math = self.vm.realm.std.math;
        let is_math = matches!(
            fast,
            FastMath::Floor
                | FastMath::Ceil
                | FastMath::Trunc
                | FastMath::Round
                | FastMath::Abs
                | FastMath::Sqrt
                | FastMath::Sin
                | FastMath::Cos
                | FastMath::Log
                | FastMath::Fround
                | FastMath::Min
                | FastMath::Max
                | FastMath::Imul
        );
        const NAMES: [&str; 25] = [
            "tan", "asin", "acos", "atan", "atan2", "sinh", "cosh", "tanh", "asinh", "acosh",
            "atanh", "exp", "expm1", "log1p", "log2", "log10", "pow", "hypot", "cbrt", "sign",
            "clz32", "round", "sin", "cos", "log",
        ];
        let me = Some(Some(Slot::pack(crate::value::Value::Obj(id))));
        let Kind::Native { name: own, .. } = self.vm.heap[id as usize].kind else {
            return None;
        };
        // A program may have put one of them in another's place.
        let name = NAMES.into_iter().find(|n| {
            self.vm
                .atoms
                .lookup(n)
                .is_some_and(|a| a == own && self.builtin(math, a) == me)
        });
        if !is_math && name.is_none() {
            return None;
        }
        let mut x = Vec::with_capacity(argc);
        for i in 0..argc {
            x.push(self.number(args + i)?);
        }
        let ints = x.iter().all(|v| v.ty == Ty::Int || v.const_int().is_some());
        match (fast, argc) {
            (FastMath::Floor | FastMath::Ceil | FastMath::Trunc | FastMath::Round, 1) if ints => {
                return Some(x[0]);
            }
            (FastMath::Floor, 1) => {
                let v = self.as_num(x[0]);
                return Some(Sv::num(self.b.ins().floor(v)));
            }
            (FastMath::Ceil, 1) => {
                let v = self.as_num(x[0]);
                return Some(Sv::num(self.b.ins().ceil(v)));
            }
            (FastMath::Trunc, 1) => {
                let v = self.as_num(x[0]);
                return Some(Sv::num(self.b.ins().trunc(v)));
            }
            (FastMath::Abs, 1) => {
                let v = self.as_num(x[0]);
                return Some(Sv::num(self.b.ins().fabs(v)));
            }
            (FastMath::Sqrt, 1) => {
                let v = self.as_num(x[0]);
                return Some(Sv::num(self.b.ins().sqrt(v)));
            }
            (FastMath::Fround, 1) => {
                let v = self.as_num(x[0]);
                let v = self.b.ins().fdemote(F32, v);
                return Some(Sv::num(self.b.ins().fpromote(F64, v)));
            }
            (FastMath::Min | FastMath::Max, 2..) => {
                let min = fast == FastMath::Min;
                if ints {
                    let mut r = self.as_int(x[0])?;
                    for v in &x[1..] {
                        let v = self.as_int(*v)?;
                        r = if min {
                            self.b.ins().smin(r, v)
                        } else {
                            self.b.ins().smax(r, v)
                        };
                    }
                    return Some(Sv::int(r));
                }
                let mut r = self.as_num(x[0]);
                for v in &x[1..] {
                    let v = self.as_num(*v);
                    r = if min {
                        self.b.ins().fmin(r, v)
                    } else {
                        self.b.ins().fmax(r, v)
                    };
                }
                return Some(Sv::num(r));
            }
            (FastMath::Imul, 2) => {
                let (a, b) = (self.to_int32(x[0]), self.to_int32(x[1]));
                return Some(Sv::int(self.b.ins().imul(a, b)));
            }
            _ => {}
        }
        let direct = name.and_then(|n| match argc {
            1 => helpers::pure1(n),
            2 => helpers::pure2(n),
            _ => helpers::pure3(n),
        });
        if let Some(f) = direct {
            let values: Vec<Value> = x.iter().map(|v| self.as_num(*v)).collect();
            let r = self.call(f, &[F64; 3][..argc], Some(F64), &values);
            return Some(Sv::num(r));
        }
        let mut values = vec![self.v_vm, self.word_const(code as u64)];
        for v in &x {
            let v = self.as_num(*v);
            values.push(v);
        }
        let mut params = vec![I64, I64];
        params.resize(2 + argc, F64);
        let helper = match argc {
            1 => helpers::math1 as *const () as usize,
            2 => helpers::math2 as *const () as usize,
            _ => helpers::math3 as *const () as usize,
        };
        Some(Sv::num(self.call(helper, &params, Some(F64), &values)))
    }
}

/// Where a cell's number is.
#[derive(Clone, Copy)]
enum Place {
    /// In this slot.
    Local(usize),
    /// Among the function's upvalues.
    Up(u32),
    /// This cell.
    Known(u32),
}

fn local_key(at: usize) -> u64 {
    1 << 40 | at as u64
}

pub(super) enum Truth {
    Known(bool),
    Is(Value),
}

fn truth_of(sv: &Sv) -> Truth {
    match sv.constant_bits() {
        Some(k) => Truth::Known(k == Slot::TRUE),
        None => Truth::Is(sv.a),
    }
}
