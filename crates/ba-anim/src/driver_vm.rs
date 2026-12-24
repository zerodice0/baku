//! Zero-Python Blender 5.3 driver expression compiler and flat bytecode VM.
//!
//! Expressions are compiled once into a flat `Vec<Op>` bytecode stream.
//! Scalar-only expressions (the vast majority of production rig drivers) run
//! on a stack-allocated `[f64; 64]` register stack with zero heap allocation
//! per evaluation. Expressions using tuples, lists, slicing, membership tests,
//! `sum`, `len`, or `noise.*` run on the value-stack interpreter over the same
//! compiled bytecode.

use crate::driver_noise::{self, NoiseBasis};
use std::{cmp::Ordering, fmt, sync::Arc};

mod intrinsics;
use intrinsics::{Intrinsic, exact_integer, round_digits};

/// `ChannelDriver.expression` is `char[256]` in Blender DNA (255 bytes + NUL).
pub const MAX_EXPRESSION_BYTES: usize = 255;
const INLINE_STACK: usize = 64;
const MAX_PARSE_DEPTH: usize = 48;
const MAX_VM_EXPRESSION_BYTES: usize = 1024;

/// Error returned when compiling a driver expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompileError {
    /// Syntax, unknown identifier, or wrong argument count.
    Syntax(String),
    /// Expression genuinely requires the Python runtime (`bpy`, imports,
    /// multi-statement code, etc.). Callers may warn and fall back to the
    /// stored `curval`.
    RequiresPython(String),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(msg) | Self::RequiresPython(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CompileError {}

/// Error returned while evaluating a compiled driver expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalError {
    Math,
    Type,
    Index,
    Limit,
}

/// A compiled Blender 5.3 driver expression.
#[derive(Clone, Debug)]
pub struct CompiledExpr {
    ops: Vec<Op>,
    consts: Vec<f64>,
    texts: Vec<Arc<str>>,
    self_paths: Vec<String>,
    scalar_only: bool,
    max_stack: usize,
}

impl CompiledExpr {
    /// Compile `expression` where `names[0]` is `"frame"` and `names[1..]` are
    /// the driver's variable names in order.
    pub fn compile(expression: &str, names: &[String]) -> Result<Self, CompileError> {
        Self::compile_with_options(expression, names, false, true)
    }

    /// Compile `expression` with optional `self` RNA-path capture (`use_self`).
    pub fn compile_with_self(
        expression: &str,
        names: &[String],
        allow_self: bool,
    ) -> Result<Self, CompileError> {
        Self::compile_with_options(expression, names, allow_self, true)
    }

    /// Compile `expression` with explicit `allow_self` and DNA length check.
    pub fn compile_with_options(
        expression: &str,
        names: &[String],
        allow_self: bool,
        enforce_dna_len: bool,
    ) -> Result<Self, CompileError> {
        let byte_limit = if enforce_dna_len { MAX_EXPRESSION_BYTES } else { MAX_VM_EXPRESSION_BYTES };
        if expression.len() > byte_limit {
            return Err(CompileError::Syntax(
                "expression exceeds length limit".into(),
            ));
        }
        let mut parser = Parser::new(expression, names, allow_self)?;
        let ast = parser.parse_expr()?;
        if !matches!(parser.token, Token::Eof) {
            if matches!(parser.token, Token::Semi) {
                return Err(CompileError::RequiresPython(
                    "multi-statement Python expressions are not supported".into(),
                ));
            }
            return Err(CompileError::Syntax("unexpected trailing tokens".into()));
        }
        let self_paths = parser.self_paths;
        let ast = fold_constants(ast);
        let mut compiler = Compiler {
            ops: Vec::with_capacity(16),
            consts: Vec::new(),
            texts: Vec::new(),
            scalar_only: true,
            depth: 0,
            max_depth: 0,
        };
        compiler.emit_expr(&ast);
        Ok(Self {
            ops: compiler.ops,
            consts: compiler.consts,
            texts: compiler.texts,
            self_paths,
            scalar_only: compiler.scalar_only,
            max_stack: compiler.max_depth.max(1),
        })
    }

    /// RNA paths referenced through `self` (relative to the driven owner struct).
    pub fn self_paths(&self) -> &[String] {
        &self.self_paths
    }

    /// Whether this expression executes on the zero-allocation scalar fast path.
    pub fn is_scalar_only(&self) -> bool {
        self.scalar_only
    }

    /// Number of bytecode instructions.
    pub fn op_count(&self) -> usize {
        self.ops.len()
    }

    /// Evaluate with `frame` and driver variable values `vars`.
    #[inline]
    pub fn eval(&self, frame: f64, vars: &[f64]) -> Result<f64, EvalError> {
        self.eval_with_self(frame, vars, &[])
    }

    /// Evaluate with `frame`, driver variable values `vars`, and resolved
    /// `self` property values matching [`Self::self_paths`].
    #[inline]
    pub fn eval_with_self(
        &self,
        frame: f64,
        vars: &[f64],
        self_vals: &[f64],
    ) -> Result<f64, EvalError> {
        self.eval_inputs(frame, vars, SelfInputs::Scalars(self_vals))
    }

    pub(crate) fn eval_with_typed_self(
        &self, frame: f64, vars: &[f64], self_vals: &[Val],
    ) -> Result<f64, EvalError> {
        self.eval_inputs(frame, vars, SelfInputs::Typed(self_vals))
    }

    fn eval_inputs(&self, frame: f64, vars: &[f64], self_vals: SelfInputs<'_>) -> Result<f64, EvalError> {
        if self.scalar_only && self_vals.all_scalar() {
            if self.max_stack <= INLINE_STACK {
                let mut stack = [0.0f64; INLINE_STACK];
                self.eval_scalar(frame, vars, self_vals, &mut stack)
            } else {
                let mut stack = vec![0.0f64; self.max_stack];
                self.eval_scalar(frame, vars, self_vals, &mut stack)
            }
        } else {
            self.eval_value(frame, vars, self_vals)
        }
    }

    /// Evaluate and convert to `f32`, returning `0.0` on math error or
    /// non-finite output (matching Blender's driver evaluator).
    #[inline]
    pub fn eval_f32(&self, frame: f64, vars: &[f64], self_vals: &[f64]) -> f32 {
        match self.eval_with_self(frame, vars, self_vals) {
            Ok(v) if v.is_finite() => v as f32,
            _ => 0.0,
        }
    }

    #[inline]
    fn eval_scalar(
        &self,
        frame: f64,
        vars: &[f64],
        self_vals: SelfInputs<'_>,
        stack: &mut [f64],
    ) -> Result<f64, EvalError> {
        let ops = self.ops.as_slice();
        let consts = self.consts.as_slice();
        let mut sp = 0usize;
        let mut pc = 0usize;
        while pc < ops.len() {
            let op = ops[pc];
            pc += 1;
            match op {
                Op::Const(i) => {
                    stack[sp] = consts[i as usize];
                    sp += 1;
                }
                Op::ConstZero => {
                    stack[sp] = 0.0;
                    sp += 1;
                }
                Op::ConstOne => {
                    stack[sp] = 1.0;
                    sp += 1;
                }
                Op::LoadFrame => {
                    stack[sp] = frame;
                    sp += 1;
                }
                Op::LoadVar(i) => {
                    stack[sp] = vars.get(i as usize).copied().unwrap_or(0.0);
                    sp += 1;
                }
                Op::LoadSelf(i) => {
                    stack[sp] = self_vals.numeric(i as usize)?;
                    sp += 1;
                }
                Op::Tuck => {
                    let b = stack[sp - 1];
                    let a = stack[sp - 2];
                    stack[sp - 2] = b;
                    stack[sp - 1] = a;
                    stack[sp] = b;
                    sp += 1;
                }
                Op::Pop => {
                    sp -= 1;
                }
                Op::Neg => {
                    let v = stack[sp - 1];
                    stack[sp - 1] = finish1(-v, v)?;
                }
                Op::BitNot => {
                    let v = stack[sp - 1];
                    if !v.is_finite() {
                        return Err(EvalError::Math);
                    }
                    stack[sp - 1] = (!(v.trunc() as i64)) as f64;
                }
                Op::Not => {
                    stack[sp - 1] = if stack[sp - 1] == 0.0 { 1.0 } else { 0.0 };
                }
                Op::Bin(bop) => {
                    sp -= 1;
                    let b = stack[sp];
                    let a = stack[sp - 1];
                    stack[sp - 1] = eval_bin(bop, a, b)?;
                }
                Op::Cmp(cop) => {
                    sp -= 1;
                    let b = stack[sp];
                    let a = stack[sp - 1];
                    stack[sp - 1] = if eval_cmp_num(cop, a, b) { 1.0 } else { 0.0 };
                }
                Op::Jump(target) => {
                    pc = target as usize;
                }
                Op::JumpIfFalsePop(target) => {
                    sp -= 1;
                    if stack[sp] == 0.0 {
                        pc = target as usize;
                    }
                }
                Op::JumpIfFalseKeep(target) => {
                    if stack[sp - 1] == 0.0 {
                        pc = target as usize;
                    } else {
                        sp -= 1;
                    }
                }
                Op::JumpIfTrueKeep(target) => {
                    if stack[sp - 1] != 0.0 {
                        pc = target as usize;
                    } else {
                        sp -= 1;
                    }
                }
                Op::Func1(f) => {
                    stack[sp - 1] = eval_func1(f, stack[sp - 1])?;
                }
                Op::Func2(f) => {
                    sp -= 1;
                    let b = stack[sp];
                    let a = stack[sp - 1];
                    stack[sp - 1] = eval_func2(f, a, b)?;
                }
                Op::Func3(f) => {
                    sp -= 2;
                    let c = stack[sp + 1];
                    let b = stack[sp];
                    let a = stack[sp - 1];
                    stack[sp - 1] = eval_func3(f, a, b, c)?;
                }
                Op::Min(n) => {
                    let n = n as usize;
                    let base = sp - n;
                    let mut best = stack[base];
                    for &v in &stack[base + 1..sp] {
                        if best > v {
                            best = v;
                        }
                    }
                    stack[base] = best;
                    sp = base + 1;
                }
                Op::Max(n) => {
                    let n = n as usize;
                    let base = sp - n;
                    let mut best = stack[base];
                    for &v in &stack[base + 1..sp] {
                        if best < v {
                            best = v;
                        }
                    }
                    stack[base] = best;
                    sp = base + 1;
                }
                Op::Hypot(n) => {
                    let n = n as usize;
                    let base = sp - n;
                    stack[base] = stack[base..sp].iter().copied().fold(0.0, f64::hypot);
                    sp = base + 1;
                }
                Op::NoiseRandom => {
                    stack[sp] = driver_noise::random();
                    sp += 1;
                }
                Op::Text(_)
                | Op::BuildSeq(_, _)
                | Op::Index
                | Op::Slice(_)
                | Op::Attr(_)
                | Op::In(_)
                | Op::Intrinsic(_, _)
                | Op::Noise1(_)
                | Op::NoiseTurb(_)
                | Op::NoiseFractal(_) => return Err(EvalError::Type),
            }
        }
        if sp == 1 {
            Ok(stack[0])
        } else {
            Err(EvalError::Limit)
        }
    }

    fn eval_value(&self, frame: f64, vars: &[f64], self_vals: SelfInputs<'_>) -> Result<f64, EvalError> {
        let mut stack: Vec<Val> = Vec::with_capacity(self.max_stack);
        let ops = self.ops.as_slice();
        let consts = self.consts.as_slice();
        let mut pc = 0usize;
        while pc < ops.len() {
            let op = ops[pc];
            pc += 1;
            match op {
                Op::Const(i) => stack.push(Val::Num(consts[i as usize])),
                Op::Text(i) => stack.push(Val::Text(self.texts[i as usize].clone())),
                Op::ConstZero => stack.push(Val::Num(0.0)),
                Op::ConstOne => stack.push(Val::Num(1.0)),
                Op::LoadFrame => stack.push(Val::Num(frame)),
                Op::LoadVar(i) => {
                    stack.push(Val::Num(vars.get(i as usize).copied().unwrap_or(0.0)))
                }
                Op::LoadSelf(i) => {
                    stack.push(self_vals.value(i as usize));
                }
                Op::Tuck => {
                    let b = stack.pop().ok_or(EvalError::Limit)?;
                    let a = stack.pop().ok_or(EvalError::Limit)?;
                    stack.push(b.clone());
                    stack.push(a);
                    stack.push(b);
                }
                Op::Pop => {
                    stack.pop().ok_or(EvalError::Limit)?;
                }
                Op::Neg => {
                    let v = pop_num(&mut stack)?;
                    stack.push(Val::Num(finish1(-v, v)?));
                }
                Op::BitNot => {
                    let v = pop_num(&mut stack)?;
                    if !v.is_finite() {
                        return Err(EvalError::Math);
                    }
                    stack.push(Val::Num((!(v.trunc() as i64)) as f64));
                }
                Op::Not => {
                    let v = stack.pop().ok_or(EvalError::Limit)?;
                    stack.push(Val::Num(if v.is_truthy() { 0.0 } else { 1.0 }));
                }
                Op::Bin(bop) => {
                    let b = stack.pop().ok_or(EvalError::Limit)?;
                    let a = stack.pop().ok_or(EvalError::Limit)?;
                    match (bop, a, b) {
                        (BinOp::Add, Val::Seq(mut x, list), Val::Seq(y, rhs)) if list == rhs => {
                            if x.len() + y.len() > MAX_VALUE_LEN {
                                return Err(EvalError::Limit);
                            }
                            x.extend(y);
                            stack.push(Val::Seq(x, list));
                        }
                        (BinOp::Add, Val::Text(x), Val::Text(y)) => {
                            if x.len() + y.len() > MAX_VALUE_LEN {
                                return Err(EvalError::Limit);
                            }
                            let mut text = String::with_capacity(x.len() + y.len());
                            text.push_str(&x);
                            text.push_str(&y);
                            stack.push(Val::Text(text.into()));
                        }
                        (_, Val::Num(x), Val::Num(y)) => stack.push(Val::Num(eval_bin(bop, x, y)?)),
                        _ => return Err(EvalError::Type),
                    }
                }
                Op::Cmp(cop) => {
                    let b = stack.pop().ok_or(EvalError::Limit)?;
                    let a = stack.pop().ok_or(EvalError::Limit)?;
                    let ok = a.compare(cop, &b)?;
                    stack.push(Val::Num(if ok { 1.0 } else { 0.0 }));
                }
                Op::Jump(target) => pc = target as usize,
                Op::JumpIfFalsePop(target) => {
                    let v = stack.pop().ok_or(EvalError::Limit)?;
                    if !v.is_truthy() {
                        pc = target as usize;
                    }
                }
                Op::JumpIfFalseKeep(target) => {
                    let truthy = stack.last().ok_or(EvalError::Limit)?.is_truthy();
                    if !truthy {
                        pc = target as usize;
                    } else {
                        stack.pop();
                    }
                }
                Op::JumpIfTrueKeep(target) => {
                    let truthy = stack.last().ok_or(EvalError::Limit)?.is_truthy();
                    if truthy {
                        pc = target as usize;
                    } else {
                        stack.pop();
                    }
                }
                Op::Func1(f) => {
                    if matches!(f, Func1::Bool) {
                        let v = stack.pop().ok_or(EvalError::Limit)?;
                        stack.push(Val::Num(if v.is_truthy() { 1.0 } else { 0.0 }));
                    } else {
                        let a = pop_num(&mut stack)?;
                        stack.push(Val::Num(eval_func1(f, a)?));
                    }
                }
                Op::Func2(f) => {
                    let b = pop_num(&mut stack)?;
                    let a = pop_num(&mut stack)?;
                    stack.push(Val::Num(eval_func2(f, a, b)?));
                }
                Op::Func3(f) => {
                    let c = pop_num(&mut stack)?;
                    let b = pop_num(&mut stack)?;
                    let a = pop_num(&mut stack)?;
                    stack.push(Val::Num(eval_func3(f, a, b, c)?));
                }
                Op::Min(n) | Op::Max(n) => {
                    let cmp = if matches!(op, Op::Max(_)) { CmpOp::Gt } else { CmpOp::Lt };
                    let base = stack.len().checked_sub(n as usize).ok_or(EvalError::Limit)?;
                    let best = match &stack[base..] {
                        [val @ (Val::Seq(..) | Val::Text(_))] => iterable_extremum(val, cmp)?,
                        args => extremum(args, cmp)?.clone(),
                    };
                    stack.truncate(base);
                    stack.push(best);
                }
                Op::Hypot(n) => {
                    let n = n as usize;
                    let base = stack.len().checked_sub(n).ok_or(EvalError::Limit)?;
                    let out = stack[base..].iter().try_fold(0.0_f64, |acc, val| {
                        Ok(acc.hypot(val.as_num()?))
                    })?;
                    stack.truncate(base);
                    stack.push(Val::Num(out));
                }
                Op::BuildSeq(n, list) => {
                    let base = stack.len().checked_sub(n as usize).ok_or(EvalError::Limit)?;
                    let items = stack.drain(base..).collect();
                    stack.push(Val::Seq(items, list));
                }
                Op::Index => {
                    let index = exact_integer(pop_num(&mut stack)?).map_err(|_| EvalError::Index)?;
                    let target = stack.pop().ok_or(EvalError::Limit)?;
                    let len = target.len()? as i64;
                    let index = if index < 0 { index + len } else { index };
                    if !(0..len).contains(&index) {
                        return Err(EvalError::Index);
                    }
                    let index = index as usize;
                    stack.push(match target {
                        Val::Seq(mut items, _) => items.swap_remove(index),
                        Val::Text(text) => Val::Text(text.chars().nth(index).unwrap().to_string().into()),
                        Val::Num(_) => return Err(EvalError::Type),
                    });
                }
                Op::Slice(mask) => {
                    let mut bound = |flag| {
                        (mask & flag != 0)
                            .then(|| exact_integer(pop_num(&mut stack)?))
                            .transpose()
                    };
                    let step = bound(4)?.unwrap_or(1);
                    let stop = bound(2)?;
                    let start = bound(1)?;
                    let target = stack.pop().ok_or(EvalError::Limit)?;
                    let len = target.len()? as i64;
                    let indices = slice_indices(len, start, stop, step)?;
                    stack.push(match target {
                        Val::Seq(items, list) => Val::Seq(indices.map(|i| items[i].clone()).collect(), list),
                        Val::Text(text) => {
                            let chars: Vec<_> = text.chars().collect();
                            Val::Text(indices.map(|i| chars[i]).collect::<String>().into())
                        }
                        Val::Num(_) => return Err(EvalError::Type),
                    });
                }
                Op::Attr(idx) => {
                    let target = stack.pop().ok_or(EvalError::Limit)?;
                    let Val::Seq(mut seq, _) = target else { return Err(EvalError::Type) };
                    if usize::from(idx) >= seq.len() {
                        return Err(EvalError::Index);
                    }
                    stack.push(seq.swap_remove(idx.into()));
                }
                Op::In(negated) => {
                    let haystack = stack.pop().ok_or(EvalError::Limit)?;
                    let needle = stack.pop().ok_or(EvalError::Limit)?;
                    let found = match (haystack, needle) {
                        (Val::Seq(items, _), needle) => items.iter().any(|v| v.equal(&needle)),
                        (Val::Text(text), Val::Text(needle)) => text.contains(needle.as_ref()),
                        _ => return Err(EvalError::Type),
                    };
                    let ok = if negated { !found } else { found };
                    stack.push(Val::Num(if ok { 1.0 } else { 0.0 }));
                }
                Op::Intrinsic(fun, n) => {
                    let base = stack.len().checked_sub(n as usize).ok_or(EvalError::Limit)?;
                    let result = fun.eval(&stack[base..])?;
                    stack.truncate(base);
                    stack.push(result);
                }
                Op::NoiseRandom => stack.push(Val::Num(driver_noise::random())),
                Op::Noise1(basis) => {
                    let v = pop_vec3(&mut stack)?;
                    stack.push(Val::Num(driver_noise::noise(v, basis)));
                }
                Op::NoiseTurb(basis) => {
                    let freq = pop_num(&mut stack)? as f32;
                    let amp = pop_num(&mut stack)? as f32;
                    let hard = pop_num(&mut stack)? != 0.0;
                    let oct = pop_num(&mut stack)?.trunc() as i32;
                    let v = pop_vec3(&mut stack)?;
                    stack.push(Val::Num(driver_noise::turbulence(
                        v, oct, hard, basis, amp, freq,
                    )));
                }
                Op::NoiseFractal(basis) => {
                    let oct = pop_num(&mut stack)? as f32;
                    let lac = pop_num(&mut stack)? as f32;
                    let h = pop_num(&mut stack)? as f32;
                    let v = pop_vec3(&mut stack)?;
                    stack.push(Val::Num(driver_noise::fractal(v, h, lac, oct, basis)));
                }
            }
        }
        if stack.len() == 1 {
            stack[0].as_num()
        } else {
            Err(EvalError::Limit)
        }
    }
}

pub(crate) const MAX_VALUE_LEN: usize = 4096;

enum SelfInputs<'a> {
    Scalars(&'a [f64]),
    Typed(&'a [Val]),
}

impl SelfInputs<'_> {
    fn all_scalar(&self) -> bool {
        match self {
            Self::Scalars(_) => true,
            Self::Typed(values) => values.iter().all(|v| matches!(v, Val::Num(_))),
        }
    }

    fn numeric(&self, i: usize) -> Result<f64, EvalError> {
        match self {
            Self::Scalars(values) => Ok(values.get(i).copied().unwrap_or(0.0)),
            Self::Typed(values) => values.get(i).map_or(Ok(0.0), Val::as_num),
        }
    }

    fn value(&self, i: usize) -> Val {
        match self {
            Self::Scalars(values) => Val::Num(values.get(i).copied().unwrap_or(0.0)),
            Self::Typed(values) => values.get(i).cloned().unwrap_or(Val::Num(0.0)),
        }
    }
}

/// Values are owned only when constructed by the program; cloned text shares its buffer.
#[derive(Clone, Debug)]
pub(crate) enum Val {
    Num(f64),
    Text(Arc<str>),
    Seq(Vec<Val>, bool), // true for lists, false for tuples and RNA vectors
}

impl Val {
    #[inline]
    fn is_truthy(&self) -> bool {
        match self {
            Self::Num(v) => *v != 0.0,
            Self::Seq(s, _) => !s.is_empty(),
            Self::Text(s) => !s.is_empty(),
        }
    }

    #[inline]
    fn as_num(&self) -> Result<f64, EvalError> {
        match self {
            Self::Num(v) => Ok(*v),
            _ => Err(EvalError::Type),
        }
    }

    fn len(&self) -> Result<usize, EvalError> {
        match self {
            Self::Seq(items, _) => Ok(items.len()),
            Self::Text(text) => Ok(text.chars().count()),
            Self::Num(_) => Err(EvalError::Type),
        }
    }

    fn items(&self) -> Result<&[Self], EvalError> {
        match self {
            Self::Seq(items, _) => Ok(items),
            _ => Err(EvalError::Type),
        }
    }

    fn equal(&self, rhs: &Self) -> bool {
        match (self, rhs) {
            (Self::Num(a), Self::Num(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Seq(a, al), Self::Seq(b, bl)) => {
                al == bl && a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.equal(b))
            }
            _ => false,
        }
    }

    fn order(&self, rhs: &Self) -> Result<Option<Ordering>, EvalError> {
        Ok(match (self, rhs) {
            (Self::Num(a), Self::Num(b)) => a.partial_cmp(b),
            (Self::Text(a), Self::Text(b)) => Some(a.cmp(b)),
            (Self::Seq(a, al), Self::Seq(b, bl)) if al == bl => {
                for (a, b) in a.iter().zip(b) {
                    if !a.equal(b) {
                        return a.order(b);
                    }
                }
                Some(a.len().cmp(&b.len()))
            }
            _ => return Err(EvalError::Type),
        })
    }

    fn compare(&self, op: CmpOp, rhs: &Self) -> Result<bool, EvalError> {
        Ok(match op {
            CmpOp::Eq => self.equal(rhs),
            CmpOp::Ne => !self.equal(rhs),
            CmpOp::Lt => self.order(rhs)? == Some(Ordering::Less),
            CmpOp::Le => self.order(rhs)?.is_some_and(Ordering::is_le),
            CmpOp::Gt => self.order(rhs)? == Some(Ordering::Greater),
            CmpOp::Ge => self.order(rhs)?.is_some_and(Ordering::is_ge),
        })
    }
}

fn extremum(items: &[Val], cmp: CmpOp) -> Result<&Val, EvalError> {
    let (first, rest) = items.split_first().ok_or(EvalError::Math)?;
    rest.iter().try_fold(first, |best, current| {
        Ok(if current.compare(cmp, best)? { current } else { best })
    })
}

fn iterable_extremum(value: &Val, cmp: CmpOp) -> Result<Val, EvalError> {
    match value {
        Val::Seq(items, _) => Ok(extremum(items, cmp)?.clone()),
        Val::Text(text) => {
            let best = if cmp == CmpOp::Gt { text.chars().max() } else { text.chars().min() }
                .ok_or(EvalError::Math)?;
            Ok(Val::Text(best.to_string().into()))
        }
        Val::Num(_) => Err(EvalError::Type),
    }
}

fn slice_indices(
    len: i64, start: Option<i64>, stop: Option<i64>, step: i64,
) -> Result<impl Iterator<Item = usize>, EvalError> {
    if step == 0 {
        return Err(EvalError::Math);
    }
    let (min, max, first, last) = if step > 0 {
        (0, len, 0, len)
    } else {
        (-1, len - 1, len - 1, -1)
    };
    let bound = |value: i64| (if value < 0 { value + len } else { value }).clamp(min, max);
    let mut index = start.map_or(first, bound);
    let end = stop.map_or(last, bound);
    Ok(std::iter::from_fn(move || {
        if if step > 0 { index >= end } else { index <= end } {
            return None;
        }
        let current = index as usize;
        index = index.saturating_add(step);
        Some(current)
    }))
}

fn pop_num(stack: &mut Vec<Val>) -> Result<f64, EvalError> {
    stack.pop().ok_or(EvalError::Limit)?.as_num()
}

fn pop_vec3(stack: &mut Vec<Val>) -> Result<[f32; 3], EvalError> {
    let val = stack.pop().ok_or(EvalError::Limit)?;
    let [x, y, z] = val.items()? else { return Err(EvalError::Type) };
    Ok([x.as_num()? as f32, y.as_num()? as f32, z.as_num()? as f32])
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Const(u32),
    Text(u32),
    ConstZero,
    ConstOne,
    LoadFrame,
    LoadVar(u32),
    LoadSelf(u32),
    Tuck,
    Pop,
    Neg,
    BitNot,
    Not,
    Bin(BinOp),
    Cmp(CmpOp),
    Jump(u32),
    JumpIfFalsePop(u32),
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    Func1(Func1),
    Func2(Func2),
    Func3(Func3),
    Min(u16),
    Max(u16),
    Hypot(u16),
    BuildSeq(u16, bool),
    Index,
    Slice(u8),
    Attr(u8),
    In(bool),
    Intrinsic(Intrinsic, u16),
    NoiseRandom,
    Noise1(NoiseBasis),
    NoiseTurb(NoiseBasis),
    NoiseFractal(NoiseBasis),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChainCmp {
    Ord(CmpOp),
    In,
    NotIn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Func1 {
    Radians,
    Degrees,
    Abs,
    Floor,
    Ceil,
    Trunc,
    Round,
    Bool,
    Erf,
    Erfc,
    Gamma,
    Lgamma,
    IsNormal,
    IsSubnormal,
    Signbit,
    Ulp,
    Isqrt,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Exp,
    Exp2,
    Expm1,
    Log,
    Log2,
    Log10,
    Log1p,
    Sqrt,
    Cbrt,
    Clamp01,
    IsFinite,
    IsInf,
    IsNan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Func2 {
    Atan2,
    LogBase,
    Pow,
    Fmod,
    Remainder,
    Copysign,
    RoundN,
    Ldexp,
    Fmax,
    Fmin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Func3 {
    Lerp,
    Clamp,
    Smoothstep,
    Fma,
}

#[inline]
fn finish1(result: f64, a: f64) -> Result<f64, EvalError> {
    if result.is_nan() && !a.is_nan() {
        Err(EvalError::Math)
    } else {
        Ok(result)
    }
}

#[inline]
fn finish2(result: f64, a: f64, b: f64) -> Result<f64, EvalError> {
    if result.is_nan() && !a.is_nan() && !b.is_nan() {
        Err(EvalError::Math)
    } else {
        Ok(result)
    }
}

#[inline]
fn eval_cmp_num(op: CmpOp, a: f64, b: f64) -> bool {
    match op {
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
        CmpOp::Lt => a < b,
        CmpOp::Le => a <= b,
        CmpOp::Gt => a > b,
        CmpOp::Ge => a >= b,
    }
}

#[inline]
fn eval_bin(op: BinOp, a: f64, b: f64) -> Result<f64, EvalError> {
    match op {
        BinOp::Add => finish2(a + b, a, b),
        BinOp::Sub => finish2(a - b, a, b),
        BinOp::Mul => finish2(a * b, a, b),
        BinOp::Div => {
            if b == 0.0 && !a.is_nan() {
                return Err(EvalError::Math);
            }
            finish2(a / b, a, b)
        }
        BinOp::FloorDiv => {
            if b == 0.0 && !a.is_nan() {
                return Err(EvalError::Math);
            }
            if a.is_nan() || b.is_nan() {
                return Ok(f64::NAN);
            }
            let r = a % b;
            let mut q = (a - r) / b;
            if r != 0.0 && ((r < 0.0) != (b < 0.0)) {
                q -= 1.0;
            }
            if q == 0.0 {
                q = 0.0f64.copysign(a / b);
            } else {
                q = q.floor();
            }
            finish2(q, a, b)
        }
        BinOp::Mod => {
            if b == 0.0 && !a.is_nan() {
                return Err(EvalError::Math);
            }
            if a.is_nan() || b.is_nan() {
                return Ok(f64::NAN);
            }
            let mut r = a % b;
            if r != 0.0 && ((r < 0.0) != (b < 0.0)) {
                r += b;
            } else if r == 0.0 {
                r = 0.0f64.copysign(b);
            }
            finish2(r, a, b)
        }
        BinOp::Pow => pow(a, b),
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
            if !a.is_finite() || !b.is_finite() {
                return Err(EvalError::Math);
            }
            let (ia, ib) = (a.trunc() as i64, b.trunc() as i64);
            let out = match op {
                BinOp::BitAnd => ia & ib,
                BinOp::BitOr => ia | ib,
                BinOp::BitXor => ia ^ ib,
                BinOp::Shl => {
                    if ib < 0 {
                        return Err(EvalError::Math);
                    }
                    ia.checked_shl(ib as u32).unwrap_or(0)
                }
                BinOp::Shr => {
                    if ib < 0 {
                        return Err(EvalError::Math);
                    }
                    if ib >= 64 {
                        if ia < 0 { -1 } else { 0 }
                    } else {
                        ia >> (ib as u32)
                    }
                }
                _ => unreachable!(),
            };
            Ok(out as f64)
        }
    }
}

#[inline]
fn pow(a: f64, b: f64) -> Result<f64, EvalError> {
    if a == 0.0 && b < 0.0 {
        return Err(EvalError::Math);
    }
    let result = a.powf(b);
    if result.is_infinite() && a.is_finite() && b.is_finite() {
        return Err(EvalError::Math);
    }
    finish2(result, a, b)
}

fn clamp_value(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

#[inline]
fn eval_func1(f: Func1, a: f64) -> Result<f64, EvalError> {
    match f {
        Func1::Radians => finish1(a * std::f64::consts::PI / 180.0, a),
        Func1::Degrees => finish1(a * 180.0 / std::f64::consts::PI, a),
        Func1::Abs => finish1(a.abs(), a),
        Func1::Floor => finish1(a.floor(), a),
        Func1::Ceil => finish1(a.ceil(), a),
        Func1::Trunc => finish1(a.trunc(), a),
        // A one-argument call uses Blender's simple expression C round().
        Func1::Round => finish1(a.round(), a),
        Func1::Erf => Ok(libm::erf(a)),
        Func1::Erfc => Ok(libm::erfc(a)),
        Func1::Gamma | Func1::Lgamma => {
            if (a <= 0.0 && a.fract() == 0.0) || a == f64::NEG_INFINITY && f == Func1::Gamma {
                return Err(EvalError::Math);
            }
            let result = if f == Func1::Gamma { libm::tgamma(a) } else { libm::lgamma(a) };
            if a.is_finite() && result.is_infinite() { return Err(EvalError::Math); }
            finish1(result, a)
        }
        Func1::IsNormal => Ok(f64::from(a.is_normal())),
        Func1::IsSubnormal => Ok(f64::from(a.is_subnormal())),
        Func1::Signbit => Ok(f64::from(a.is_sign_negative())),
        Func1::Ulp => {
            let a = a.abs();
            Ok(if a == f64::MAX { a - libm::nextafter(a, 0.0) }
                else if a.is_finite() { libm::nextafter(a, f64::INFINITY) - a }
                else { a })
        }
        Func1::Isqrt => Ok(u64::try_from(exact_integer(a)?).map_err(|_| EvalError::Math)?.isqrt() as f64),
        Func1::Bool => Ok(if a != 0.0 { 1.0 } else { 0.0 }),
        Func1::Sin => finish1(a.sin(), a),
        Func1::Cos => finish1(a.cos(), a),
        Func1::Tan => finish1(a.tan(), a),
        Func1::Asin => finish1(a.asin(), a),
        Func1::Acos => finish1(a.acos(), a),
        Func1::Atan => finish1(a.atan(), a),
        Func1::Sinh => finish1(a.sinh(), a),
        Func1::Cosh => finish1(a.cosh(), a),
        Func1::Tanh => finish1(a.tanh(), a),
        Func1::Asinh => finish1(a.asinh(), a),
        Func1::Acosh => {
            if a < 1.0 {
                return Err(EvalError::Math);
            }
            finish1(a.acosh(), a)
        }
        Func1::Atanh => {
            if !(-1.0 < a && a < 1.0) && !a.is_nan() {
                return Err(EvalError::Math);
            }
            finish1(a.atanh(), a)
        }
        Func1::Exp => finish1(a.exp(), a),
        Func1::Exp2 => finish1(a.exp2(), a),
        Func1::Expm1 => finish1(a.exp_m1(), a),
        Func1::Log => {
            if a <= 0.0 {
                return Err(EvalError::Math);
            }
            finish1(a.ln(), a)
        }
        Func1::Log2 => {
            if a <= 0.0 {
                return Err(EvalError::Math);
            }
            finish1(a.log2(), a)
        }
        Func1::Log10 => {
            if a <= 0.0 {
                return Err(EvalError::Math);
            }
            finish1(a.log10(), a)
        }
        Func1::Log1p => {
            if a <= -1.0 {
                return Err(EvalError::Math);
            }
            finish1(a.ln_1p(), a)
        }
        Func1::Sqrt => {
            if a < 0.0 {
                return Err(EvalError::Math);
            }
            finish1(a.sqrt(), a)
        }
        Func1::Cbrt => finish1(a.cbrt(), a),
        Func1::Clamp01 => Ok(clamp_value(a, 0.0, 1.0)),
        Func1::IsFinite => Ok(if a.is_finite() { 1.0 } else { 0.0 }),
        Func1::IsInf => Ok(if a.is_infinite() { 1.0 } else { 0.0 }),
        Func1::IsNan => Ok(if a.is_nan() { 1.0 } else { 0.0 }),
    }
}

#[inline]
fn eval_func2(f: Func2, a: f64, b: f64) -> Result<f64, EvalError> {
    match f {
        Func2::Atan2 => finish2(a.atan2(b), a, b),
        Func2::LogBase => {
            if a <= 0.0 || b <= 0.0 {
                return Err(EvalError::Math);
            }
            let la = a.ln();
            let lb = b.ln();
            if lb == 0.0 {
                return Err(EvalError::Math);
            }
            finish2(la / lb, a, b)
        }
        Func2::Pow => pow(a, b),
        Func2::Fmod => {
            if !a.is_nan() && !b.is_nan() {
                if b == 0.0 || a.is_infinite() {
                    return Err(EvalError::Math);
                }
                if b.is_infinite() {
                    return Ok(a);
                }
            }
            finish2(a % b, a, b)
        }
        Func2::Remainder => {
            if !a.is_nan() && !b.is_nan() && (b == 0.0 || a.is_infinite()) {
                return Err(EvalError::Math);
            }
            if b.is_infinite() {
                return Ok(a);
            }
            finish2(libm::remainder(a, b), a, b)
        }
        Func2::Copysign => Ok(a.copysign(b)),
        Func2::RoundN => round_digits(a, exact_integer(b)?),
        Func2::Fmax => Ok(a.max(b)),
        Func2::Fmin => Ok(a.min(b)),
        Func2::Ldexp => {
            let exponent = exact_integer(b)?.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            let result = libm::ldexp(a, exponent);
            if a.is_finite() && result.is_infinite() { Err(EvalError::Math) } else { Ok(result) }
        }
    }
}

#[inline]
fn eval_func3(f: Func3, a: f64, b: f64, c: f64) -> Result<f64, EvalError> {
    match f {
        Func3::Fma => {
            let result = a.mul_add(b, c);
            if result.is_nan() && !a.is_nan() && !b.is_nan() && !c.is_nan()
                || result.is_infinite() && a.is_finite() && b.is_finite() && c.is_finite()
            {
                Err(EvalError::Math)
            } else {
                Ok(result)
            }
        }
        Func3::Lerp => {
            let r = a * (1.0 - c) + b * c;
            if r.is_nan() && !a.is_nan() && !b.is_nan() && !c.is_nan() {
                Err(EvalError::Math)
            } else {
                Ok(r)
            }
        }
        Func3::Clamp => Ok(clamp_value(a, b, c)),
        Func3::Smoothstep => {
            let denom = b - a;
            if denom == 0.0 && !(c - a).is_nan() {
                return Err(EvalError::Math);
            }
            let t = clamp_value((c - a) / denom, 0.0, 1.0);
            let r = t * t * (3.0 - 2.0 * t);
            if r.is_nan() && !a.is_nan() && !b.is_nan() && !c.is_nan() {
                Err(EvalError::Math)
            } else {
                Ok(r)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// AST & constant folding

enum Ast {
    Const(f64),
    Frame,
    Var(u32),
    SelfSlot(u32),
    Neg(Box<Ast>),
    BitNot(Box<Ast>),
    Not(Box<Ast>),
    Bin(BinOp, Box<Ast>, Box<Ast>),
    Compare(Vec<ChainCmp>, Vec<Ast>),
    And(Box<Ast>, Box<Ast>),
    Or(Box<Ast>, Box<Ast>),
    Cond {
        cond: Box<Ast>,
        then_e: Box<Ast>,
        else_e: Box<Ast>,
    },
    Func1(Func1, Box<Ast>),
    Func2(Func2, Box<Ast>, Box<Ast>),
    Func3(Func3, Box<Ast>, Box<Ast>, Box<Ast>),
    Min(Vec<Ast>),
    Max(Vec<Ast>),
    Hypot(Vec<Ast>),
    Text(String),
    Seq(Vec<Ast>, bool),
    Index(Box<Ast>, Box<Ast>),
    Slice {
        target: Box<Ast>,
        start: Option<Box<Ast>>,
        stop: Option<Box<Ast>>,
        step: Option<Box<Ast>>,
    },
    Attr(Box<Ast>, u8),
    Intrinsic(Intrinsic, Vec<Ast>),
    NoiseRandom,
    Noise1(NoiseBasis, Box<Ast>),
    NoiseTurb {
        basis: NoiseBasis,
        pos: Box<Ast>,
        oct: Box<Ast>,
        hard: Box<Ast>,
        amp: Box<Ast>,
        freq: Box<Ast>,
    },
    NoiseFractal {
        basis: NoiseBasis,
        pos: Box<Ast>,
        h: Box<Ast>,
        lac: Box<Ast>,
        oct: Box<Ast>,
    },
}

fn fold_constants(ast: Ast) -> Ast {
    match ast {
        Ast::Neg(a) => {
            let a = fold_constants(*a);
            if let Ast::Const(v) = a
                && let Ok(r) = finish1(-v, v)
            {
                return Ast::Const(r);
            }
            Ast::Neg(Box::new(a))
        }
        Ast::BitNot(a) => {
            let a = fold_constants(*a);
            if let Ast::Const(v) = a
                && v.is_finite()
            {
                return Ast::Const((!(v.trunc() as i64)) as f64);
            }
            Ast::BitNot(Box::new(a))
        }
        Ast::Not(a) => {
            let a = fold_constants(*a);
            if let Ast::Const(v) = a {
                return Ast::Const(if v == 0.0 { 1.0 } else { 0.0 });
            }
            Ast::Not(Box::new(a))
        }
        Ast::Bin(op, a, b) => {
            let a = fold_constants(*a);
            let b = fold_constants(*b);
            if let (Ast::Const(x), Ast::Const(y)) = (&a, &b)
                && let Ok(r) = eval_bin(op, *x, *y)
            {
                return Ast::Const(r);
            }
            Ast::Bin(op, Box::new(a), Box::new(b))
        }
        Ast::Func1(f, a) => {
            let a = fold_constants(*a);
            if let Ast::Const(x) = a
                && let Ok(r) = eval_func1(f, x)
            {
                return Ast::Const(r);
            }
            Ast::Func1(f, Box::new(a))
        }
        Ast::Func2(f, a, b) => {
            let a = fold_constants(*a);
            let b = fold_constants(*b);
            if let (Ast::Const(x), Ast::Const(y)) = (&a, &b)
                && let Ok(r) = eval_func2(f, *x, *y)
            {
                return Ast::Const(r);
            }
            Ast::Func2(f, Box::new(a), Box::new(b))
        }
        Ast::Func3(f, a, b, c) => {
            let a = fold_constants(*a);
            let b = fold_constants(*b);
            let c = fold_constants(*c);
            if let (Ast::Const(x), Ast::Const(y), Ast::Const(z)) = (&a, &b, &c)
                && let Ok(r) = eval_func3(f, *x, *y, *z)
            {
                return Ast::Const(r);
            }
            Ast::Func3(f, Box::new(a), Box::new(b), Box::new(c))
        }
        Ast::Cond {
            cond,
            then_e,
            else_e,
        } => {
            let cond = fold_constants(*cond);
            let then_e = fold_constants(*then_e);
            let else_e = fold_constants(*else_e);
            if let Ast::Const(c) = cond {
                return if c != 0.0 { then_e } else { else_e };
            }
            Ast::Cond {
                cond: Box::new(cond),
                then_e: Box::new(then_e),
                else_e: Box::new(else_e),
            }
        }
        Ast::And(a, b) => Ast::And(Box::new(fold_constants(*a)), Box::new(fold_constants(*b))),
        Ast::Or(a, b) => Ast::Or(Box::new(fold_constants(*a)), Box::new(fold_constants(*b))),
        Ast::Compare(ops, vals) => {
            Ast::Compare(ops, vals.into_iter().map(fold_constants).collect())
        }
        Ast::Min(vals) => Ast::Min(vals.into_iter().map(fold_constants).collect()),
        Ast::Max(vals) => Ast::Max(vals.into_iter().map(fold_constants).collect()),
        Ast::Hypot(vals) => Ast::Hypot(vals.into_iter().map(fold_constants).collect()),
        Ast::Seq(vals, list) => Ast::Seq(vals.into_iter().map(fold_constants).collect(), list),
        Ast::Index(a, b) => Ast::Index(Box::new(fold_constants(*a)), Box::new(fold_constants(*b))),
        Ast::Slice {
            target,
            start,
            stop,
            step,
        } => Ast::Slice {
            target: Box::new(fold_constants(*target)),
            start: start.map(|e| Box::new(fold_constants(*e))),
            stop: stop.map(|e| Box::new(fold_constants(*e))),
            step: step.map(|e| Box::new(fold_constants(*e))),
        },
        Ast::Attr(a, i) => Ast::Attr(Box::new(fold_constants(*a)), i),
        Ast::Intrinsic(fun, args) => Ast::Intrinsic(fun, args.into_iter().map(fold_constants).collect()),
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Bytecode emitter

struct Compiler {
    ops: Vec<Op>,
    consts: Vec<f64>,
    texts: Vec<Arc<str>>,
    scalar_only: bool,
    depth: usize,
    max_depth: usize,
}

impl Compiler {
    fn push_depth(&mut self, n: usize) {
        self.depth += n;
        if self.depth > self.max_depth {
            self.max_depth = self.depth;
        }
    }

    fn emit(&mut self, op: Op) -> usize {
        let idx = self.ops.len();
        self.ops.push(op);
        idx
    }

    fn patch_jump(&mut self, at: usize, target: usize) {
        let t = target as u32;
        match &mut self.ops[at] {
            Op::Jump(d)
            | Op::JumpIfFalsePop(d)
            | Op::JumpIfFalseKeep(d)
            | Op::JumpIfTrueKeep(d) => *d = t,
            _ => unreachable!(),
        }
    }

    fn emit_const(&mut self, v: f64) {
        if v.to_bits() == 0.0f64.to_bits() {
            self.emit(Op::ConstZero);
        } else if v.to_bits() == 1.0f64.to_bits() {
            self.emit(Op::ConstOne);
        } else {
            let bits = v.to_bits();
            let idx = self
                .consts
                .iter()
                .position(|c| c.to_bits() == bits)
                .unwrap_or_else(|| {
                    let i = self.consts.len();
                    self.consts.push(v);
                    i
                });
            self.emit(Op::Const(idx as u32));
        }
        self.push_depth(1);
    }

    fn emit_cmp_op(&mut self, op: ChainCmp) {
        match op {
            ChainCmp::Ord(c) => {
                self.emit(Op::Cmp(c));
            }
            ChainCmp::In => {
                self.scalar_only = false;
                self.emit(Op::In(false));
            }
            ChainCmp::NotIn => {
                self.scalar_only = false;
                self.emit(Op::In(true));
            }
        }
        self.depth -= 1;
    }

    fn emit_expr(&mut self, ast: &Ast) {
        match ast {
            Ast::Const(v) => self.emit_const(*v),
            Ast::Frame => {
                self.emit(Op::LoadFrame);
                self.push_depth(1);
            }
            Ast::Var(i) => {
                self.emit(Op::LoadVar(*i));
                self.push_depth(1);
            }
            Ast::SelfSlot(i) => {
                self.emit(Op::LoadSelf(*i));
                self.push_depth(1);
            }
            Ast::Neg(a) => {
                self.emit_expr(a);
                self.emit(Op::Neg);
            }
            Ast::BitNot(a) => {
                self.emit_expr(a);
                self.emit(Op::BitNot);
            }
            Ast::Not(a) => {
                self.emit_expr(a);
                self.emit(Op::Not);
            }
            Ast::Bin(op, a, b) => {
                self.emit_expr(a);
                self.emit_expr(b);
                self.emit(Op::Bin(*op));
                self.depth -= 1;
            }
            Ast::Compare(ops, vals) => {
                if ops.len() == 1 {
                    self.emit_expr(&vals[0]);
                    self.emit_expr(&vals[1]);
                    self.emit_cmp_op(ops[0]);
                    return;
                }
                // Short-circuiting chained comparison: a op0 b op1 c ...
                // Stack invariant before each step: [left]
                let base_depth = self.depth;
                self.emit_expr(&vals[0]);
                let mut fail_jumps = Vec::with_capacity(ops.len() - 1);
                for (i, &op) in ops.iter().enumerate() {
                    let is_last = i + 1 == ops.len();
                    self.emit_expr(&vals[i + 1]); // [left, right]
                    if is_last {
                        self.emit_cmp_op(op); // [result]
                    } else {
                        // [left, right] -> Tuck [right, left, right] -> cmp [right, bool]
                        self.emit(Op::Tuck);
                        self.push_depth(1);
                        self.emit_cmp_op(op);
                        let j = self.emit(Op::JumpIfFalsePop(0));
                        self.depth -= 1;
                        fail_jumps.push(j);
                    }
                }
                let j_end = self.emit(Op::Jump(0));
                let fail_pc = self.ops.len();
                for j in fail_jumps {
                    self.patch_jump(j, fail_pc);
                }
                self.emit(Op::Pop);
                self.emit(Op::ConstZero);
                let end_pc = self.ops.len();
                self.patch_jump(j_end, end_pc);
                self.depth = base_depth + 1;
            }
            Ast::And(a, b) => {
                self.emit_expr(a);
                let j = self.emit(Op::JumpIfFalseKeep(0));
                self.depth -= 1;
                self.emit_expr(b);
                let end = self.ops.len();
                self.patch_jump(j, end);
            }
            Ast::Or(a, b) => {
                self.emit_expr(a);
                let j = self.emit(Op::JumpIfTrueKeep(0));
                self.depth -= 1;
                self.emit_expr(b);
                let end = self.ops.len();
                self.patch_jump(j, end);
            }
            Ast::Cond {
                cond,
                then_e,
                else_e,
            } => {
                self.emit_expr(cond);
                let j_else = self.emit(Op::JumpIfFalsePop(0));
                self.depth -= 1;
                self.emit_expr(then_e);
                let j_end = self.emit(Op::Jump(0));
                self.depth -= 1;
                let else_pc = self.ops.len();
                self.patch_jump(j_else, else_pc);
                self.emit_expr(else_e);
                let end_pc = self.ops.len();
                self.patch_jump(j_end, end_pc);
            }
            Ast::Func1(f, a) => {
                self.emit_expr(a);
                self.emit(Op::Func1(*f));
            }
            Ast::Func2(f, a, b) => {
                self.emit_expr(a);
                self.emit_expr(b);
                self.emit(Op::Func2(*f));
                self.depth -= 1;
            }
            Ast::Func3(f, a, b, c) => {
                self.emit_expr(a);
                self.emit_expr(b);
                self.emit_expr(c);
                self.emit(Op::Func3(*f));
                self.depth -= 2;
            }
            Ast::Min(args) => {
                for a in args {
                    self.emit_expr(a);
                }
                self.emit(Op::Min(args.len() as u16));
                self.depth -= args.len() - 1;
            }
            Ast::Max(args) => {
                for a in args {
                    self.emit_expr(a);
                }
                self.emit(Op::Max(args.len() as u16));
                self.depth -= args.len() - 1;
            }
            Ast::Hypot(args) => {
                if args.is_empty() {
                    self.emit(Op::ConstZero);
                    self.push_depth(1);
                } else {
                    for a in args {
                        self.emit_expr(a);
                    }
                    self.emit(Op::Hypot(args.len() as u16));
                    self.depth -= args.len() - 1;
                }
            }
            Ast::Text(text) => {
                self.scalar_only = false;
                let index = self.texts.len() as u32;
                self.texts.push(Arc::from(text.as_str()));
                self.emit(Op::Text(index));
                self.push_depth(1);
            }
            Ast::Seq(items, list) => {
                self.scalar_only = false;
                for item in items {
                    self.emit_expr(item);
                }
                self.emit(Op::BuildSeq(items.len() as u16, *list));
                if items.is_empty() {
                    self.push_depth(1);
                } else {
                    self.depth -= items.len() - 1;
                }
            }
            Ast::Index(target, idx) => {
                self.scalar_only = false;
                self.emit_expr(target);
                self.emit_expr(idx);
                self.emit(Op::Index);
                self.depth -= 1;
            }
            Ast::Slice {
                target,
                start,
                stop,
                step,
            } => {
                self.scalar_only = false;
                self.emit_expr(target);
                let mut mask = 0u8;
                let mut extra = 0usize;
                if let Some(s) = start {
                    self.emit_expr(s);
                    mask |= 1;
                    extra += 1;
                }
                if let Some(s) = stop {
                    self.emit_expr(s);
                    mask |= 2;
                    extra += 1;
                }
                if let Some(s) = step {
                    self.emit_expr(s);
                    mask |= 4;
                    extra += 1;
                }
                self.emit(Op::Slice(mask));
                self.depth -= extra;
            }
            Ast::Attr(target, idx) => {
                self.scalar_only = false;
                self.emit_expr(target);
                self.emit(Op::Attr(*idx));
            }
            Ast::Intrinsic(fun, args) => {
                self.scalar_only = false;
                for arg in args {
                    self.emit_expr(arg);
                }
                self.emit(Op::Intrinsic(*fun, args.len() as u16));
                if args.is_empty() {
                    self.push_depth(1);
                } else {
                    self.depth -= args.len() - 1;
                }
            }
            Ast::NoiseRandom => {
                self.emit(Op::NoiseRandom);
                self.push_depth(1);
            }
            Ast::Noise1(basis, pos) => {
                self.scalar_only = false;
                self.emit_expr(pos);
                self.emit(Op::Noise1(*basis));
            }
            Ast::NoiseTurb {
                basis,
                pos,
                oct,
                hard,
                amp,
                freq,
            } => {
                self.scalar_only = false;
                self.emit_expr(pos);
                self.emit_expr(oct);
                self.emit_expr(hard);
                self.emit_expr(amp);
                self.emit_expr(freq);
                self.emit(Op::NoiseTurb(*basis));
                self.depth -= 4;
            }
            Ast::NoiseFractal {
                basis,
                pos,
                h,
                lac,
                oct,
            } => {
                self.scalar_only = false;
                self.emit_expr(pos);
                self.emit_expr(h);
                self.emit_expr(lac);
                self.emit_expr(oct);
                self.emit(Op::NoiseFractal(*basis));
                self.depth -= 3;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Lexer

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Eof,
    Number(f64),
    Str(String),
    Ident(String),
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    SlashSlash,
    Percent,
    Tilde,
    Amp,
    Pipe,
    Caret,
    Shl,
    Shr,
    Comma,
    Dot,
    Colon,
    Semi,
    Assign,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    In,
    If,
    Else,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn next_token(&mut self) -> Result<Token, CompileError> {
        loop {
            while self
                .peek(0)
                .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
            {
                self.pos += 1;
            }
            if self.peek(0) == Some(b'#') {
                while self.peek(0).is_some_and(|b| b != b'\n') {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
        let Some(byte) = self.peek(0) else {
            return Ok(Token::Eof);
        };
        if byte.is_ascii_digit()
            || (byte == b'.' && self.peek(1).is_some_and(|b| b.is_ascii_digit()))
        {
            return self.lex_number();
        }
        if byte == b'"' || byte == b'\'' {
            return self.lex_string(byte);
        }
        if let Some(next) = self.peek(1) {
            let two = match (byte, next) {
                (b'*', b'*') => Some(Token::StarStar),
                (b'/', b'/') => Some(Token::SlashSlash),
                (b'<', b'<') => Some(Token::Shl),
                (b'>', b'>') => Some(Token::Shr),
                (b'=', b'=') => Some(Token::Eq),
                (b'!', b'=') => Some(Token::Ne),
                (b'<', b'=') => Some(Token::Le),
                (b'>', b'=') => Some(Token::Ge),
                _ => None,
            };
            if let Some(tok) = two {
                self.pos += 2;
                return Ok(tok);
            }
        }
        let one = match byte {
            b'+' => Some(Token::Plus),
            b'-' => Some(Token::Minus),
            b'*' => Some(Token::Star),
            b'/' => Some(Token::Slash),
            b'%' => Some(Token::Percent),
            b'~' => Some(Token::Tilde),
            b'&' => Some(Token::Amp),
            b'|' => Some(Token::Pipe),
            b'^' => Some(Token::Caret),
            b',' => Some(Token::Comma),
            b'.' => Some(Token::Dot),
            b':' => Some(Token::Colon),
            b';' => Some(Token::Semi),
            b'=' => Some(Token::Assign),
            b'(' => Some(Token::LParen),
            b')' => Some(Token::RParen),
            b'[' => Some(Token::LBracket),
            b']' => Some(Token::RBracket),
            b'<' => Some(Token::Lt),
            b'>' => Some(Token::Gt),
            _ => None,
        };
        if let Some(tok) = one {
            self.pos += 1;
            return Ok(tok);
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = self.pos;
            while self
                .peek(0)
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                self.pos += 1;
            }
            let text = std::str::from_utf8(&self.bytes[start..self.pos])
                .map_err(|_| CompileError::Syntax("invalid identifier".into()))?;
            return Ok(match text {
                "and" => Token::And,
                "or" => Token::Or,
                "not" => Token::Not,
                "in" => Token::In,
                "if" => Token::If,
                "else" => Token::Else,
                _ => Token::Ident(text.to_owned()),
            });
        }
        Err(CompileError::Syntax("invalid character".into()))
    }

    fn lex_number(&mut self) -> Result<Token, CompileError> {
        if self.peek(0) == Some(b'0')
            && let Some(prefix) = self.peek(1)
        {
            let radix = match prefix {
                b'x' | b'X' => Some(16u32),
                b'o' | b'O' => Some(8u32),
                b'b' | b'B' => Some(2u32),
                _ => None,
            };
            if let Some(radix) = radix {
                self.pos += 2;
                if self.peek(0) == Some(b'_') {
                    self.pos += 1;
                }
                let mut value = 0.0_f64;
                let mut found = false;
                while let Some(digit) = self.peek(0).and_then(|b| (b as char).to_digit(radix)) {
                    found = true;
                    value = value.mul_add(f64::from(radix), f64::from(digit));
                    self.pos += 1;
                    if self.peek(0) == Some(b'_') {
                        self.pos += 1;
                        if self.peek(0).and_then(|b| (b as char).to_digit(radix)).is_none() {
                            return Err(CompileError::Syntax("invalid integer literal".into()));
                        }
                    }
                }
                if !found {
                    return Err(CompileError::Syntax("invalid integer literal".into()));
                }
                return Ok(Token::Number(value));
            }
        }
        let start = self.pos;
        let mut is_float = false;
        while self
            .peek(0)
            .is_some_and(|b| b.is_ascii_digit() || b == b'_')
        {
            self.pos += 1;
        }
        if self.peek(0) == Some(b'.') {
            is_float = true;
            self.pos += 1;
            while self
                .peek(0)
                .is_some_and(|b| b.is_ascii_digit() || b == b'_')
            {
                self.pos += 1;
            }
        }
        if matches!(self.peek(0), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(0), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek(0).is_some_and(|b| b.is_ascii_digit()) {
                return Err(CompileError::Syntax("invalid number exponent".into()));
            }
            while self
                .peek(0)
                .is_some_and(|b| b.is_ascii_digit() || b == b'_')
            {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| CompileError::Syntax("invalid number".into()))?;
        let cleaned: std::borrow::Cow<'_, str> = if raw.contains('_') {
            let bytes = raw.as_bytes();
            if bytes.iter().enumerate().any(|(i, &b)| {
                b == b'_' && (i == 0 || i + 1 == bytes.len()
                    || !bytes[i - 1].is_ascii_digit() || !bytes[i + 1].is_ascii_digit())
            }) {
                return Err(CompileError::Syntax("invalid digit separator".into()));
            }
            raw.replace('_', "").into()
        } else {
            raw.into()
        };
        if !is_float && cleaned.starts_with('0') && cleaned.bytes().any(|b| b != b'0') {
            return Err(CompileError::Syntax(
                "octal literals are not supported".into(),
            ));
        }
        let value = cleaned.parse::<f64>()
            .map_err(|_| CompileError::Syntax("invalid number".into()))?;
        Ok(Token::Number(value))
    }

    fn lex_string(&mut self, quote: u8) -> Result<Token, CompileError> {
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek(0) {
            self.pos += 1;
            if b == quote {
                return Ok(Token::Str(out));
            }
            if b == b'\\' {
                let Some(esc) = self.peek(0) else {
                    return Err(CompileError::Syntax("unterminated string".into()));
                };
                self.pos += 1;
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'\\' => out.push('\\'),
                    b'\'' => out.push('\''),
                    b'"' => out.push('"'),
                    b'a' => out.push('\x07'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'v' => out.push('\x0b'),
                    b'\n' => (),
                    b'x' | b'u' | b'U' => {
                        let count = if esc == b'x' { 2 } else if esc == b'u' { 4 } else { 8 };
                        let end = self.pos + count;
                        let digits = self.bytes.get(self.pos..end)
                            .and_then(|x| std::str::from_utf8(x).ok())
                            .filter(|x| x.bytes().all(|b| b.is_ascii_hexdigit()))
                            .ok_or_else(|| CompileError::Syntax("invalid string escape".into()))?;
                        let ch = u32::from_str_radix(digits, 16).ok().and_then(char::from_u32)
                            .ok_or_else(|| CompileError::Syntax("invalid Unicode escape".into()))?;
                        out.push(ch);
                        self.pos = end;
                    }
                    b'0'..=b'7' => {
                        let mut value = u32::from(esc - b'0');
                        for _ in 0..2 {
                            let Some(next @ b'0'..=b'7') = self.peek(0) else { break };
                            self.pos += 1;
                            value = value * 8 + u32::from(next - b'0');
                        }
                        out.push(char::from_u32(value).unwrap());
                    }
                    _ => {
                        out.push('\\');
                        self.pos -= 1;
                        let ch = self.string_char()?;
                        out.push(ch);
                    }
                }
            } else if matches!(b, b'\n' | b'\r') {
                return Err(CompileError::Syntax("unterminated string".into()));
            } else if b.is_ascii() {
                out.push(b as char);
            } else {
                self.pos -= 1;
                out.push(self.string_char()?);
            }
        }
        Err(CompileError::Syntax("unterminated string".into()))
    }

    fn string_char(&mut self) -> Result<char, CompileError> {
        // The lexer borrows the bytes of a str, and callers position us at
        // the leading byte, not at a UTF-8 continuation byte.
        let width = match self.bytes[self.pos] {
            0..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        let end = self.pos + width;
        let ch = self.bytes.get(self.pos..end)
            .and_then(|x| std::str::from_utf8(x).ok())
            .and_then(|s| s.chars().next())
            .ok_or_else(|| CompileError::Syntax("invalid string character".into()))?;
        self.pos = end;
        Ok(ch)
    }
}

// ---------------------------------------------------------------------------
// Parser

enum CallArg {
    Pos(Ast),
    Kw(String, Ast),
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    token: Token,
    names: &'a [String],
    allow_self: bool,
    self_paths: Vec<String>,
    depth: usize,
}

fn is_python_only_ident(name: &str) -> bool {
    matches!(
        name,
        "bpy"
            | "import"
            | "from"
            | "__import__"
            | "lambda"
            | "eval"
            | "exec"
            | "compile"
            | "open"
            | "getattr"
            | "setattr"
            | "delattr"
            | "hasattr"
            | "globals"
            | "locals"
            | "vars"
            | "def"
            | "class"
            | "depsgraph"
            | "os"
            | "sys"
            | "mathutils"
    )
}

fn swizzle_index(name: &str) -> Option<u8> {
    match name {
        "x" | "r" => Some(0),
        "y" | "g" => Some(1),
        "z" | "b" => Some(2),
        "w" | "a" => Some(3),
        _ => None,
    }
}

fn known_vec_len(path: &str) -> Option<usize> {
    let tail = path.rsplit('.').next().unwrap_or(path);
    match tail {
        "location"
        | "rotation_euler"
        | "scale"
        | "delta_location"
        | "delta_rotation_euler"
        | "delta_scale"
        | "gravity" => Some(3),
        "rotation_quaternion"
        | "rotation_axis_angle"
        | "delta_rotation_quaternion"
        | "color"
        | "diffuse_color" => Some(4),
        _ => None,
    }
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, names: &'a [String], allow_self: bool) -> Result<Self, CompileError> {
        let mut lexer = Lexer::new(src);
        let token = lexer.next_token()?;
        Ok(Self {
            lexer,
            token,
            names,
            allow_self,
            self_paths: Vec::new(),
            depth: 0,
        })
    }

    fn advance(&mut self) -> Result<(), CompileError> {
        self.token = self.lexer.next_token()?;
        Ok(())
    }

    fn intern_self_path(&mut self, path: String) -> u32 {
        if let Some(i) = self.self_paths.iter().position(|p| p == &path) {
            i as u32
        } else {
            let i = self.self_paths.len() as u32;
            self.self_paths.push(path);
            i
        }
    }

    fn descend(&mut self, parse: impl FnOnce(&mut Self) -> Result<Ast, CompileError>) -> Result<Ast, CompileError> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(CompileError::Syntax("expression exceeds nesting limit".into()));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    fn parse_expr(&mut self) -> Result<Ast, CompileError> {
        self.descend(Self::parse_conditional)
    }

    fn parse_conditional(&mut self) -> Result<Ast, CompileError> {
        let body = self.parse_or()?;
        if matches!(self.token, Token::If) {
            self.advance()?;
            let cond = self.parse_or()?;
            if !matches!(self.token, Token::Else) {
                return Err(CompileError::Syntax("expected else".into()));
            }
            self.advance()?;
            let else_e = self.parse_expr()?;
            return Ok(Ast::Cond {
                cond: Box::new(cond),
                then_e: Box::new(body),
                else_e: Box::new(else_e),
            });
        }
        Ok(body)
    }

    fn parse_or(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_and()?;
        while matches!(self.token, Token::Or) {
            self.advance()?;
            let right = self.parse_and()?;
            left = Ast::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_not()?;
        while matches!(self.token, Token::And) {
            self.advance()?;
            let right = self.parse_not()?;
            left = Ast::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Ast, CompileError> {
        if matches!(self.token, Token::Not) {
            self.advance()?;
            return Ok(Ast::Not(Box::new(self.descend(Self::parse_not)?)));
        }
        self.parse_cmp()
    }

    fn next_cmp_op(&mut self) -> Result<Option<ChainCmp>, CompileError> {
        let op = match &self.token {
            Token::Eq => Some(ChainCmp::Ord(CmpOp::Eq)),
            Token::Ne => Some(ChainCmp::Ord(CmpOp::Ne)),
            Token::Lt => Some(ChainCmp::Ord(CmpOp::Lt)),
            Token::Le => Some(ChainCmp::Ord(CmpOp::Le)),
            Token::Gt => Some(ChainCmp::Ord(CmpOp::Gt)),
            Token::Ge => Some(ChainCmp::Ord(CmpOp::Ge)),
            Token::In => Some(ChainCmp::In),
            Token::Not => {
                self.advance()?;
                if matches!(self.token, Token::In) {
                    self.advance()?;
                    return Ok(Some(ChainCmp::NotIn));
                }
                return Err(CompileError::Syntax("expected 'in' after 'not'".into()));
            }
            _ => return Ok(None),
        };
        if op.is_some() {
            self.advance()?;
        }
        Ok(op)
    }

    fn parse_cmp(&mut self) -> Result<Ast, CompileError> {
        let first = self.parse_bitor()?;
        let Some(op) = self.next_cmp_op()? else {
            return Ok(first);
        };
        let mut ops = vec![op];
        let mut vals = vec![first, self.parse_bitor()?];
        while let Some(op) = self.next_cmp_op()? {
            ops.push(op);
            vals.push(self.parse_bitor()?);
        }
        Ok(Ast::Compare(ops, vals))
    }

    fn parse_bitor(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_bitxor()?;
        while matches!(self.token, Token::Pipe) {
            self.advance()?;
            left = Ast::Bin(BinOp::BitOr, Box::new(left), Box::new(self.parse_bitxor()?));
        }
        Ok(left)
    }

    fn parse_bitxor(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_bitand()?;
        while matches!(self.token, Token::Caret) {
            self.advance()?;
            left = Ast::Bin(
                BinOp::BitXor,
                Box::new(left),
                Box::new(self.parse_bitand()?),
            );
        }
        Ok(left)
    }

    fn parse_bitand(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_shift()?;
        while matches!(self.token, Token::Amp) {
            self.advance()?;
            left = Ast::Bin(BinOp::BitAnd, Box::new(left), Box::new(self.parse_shift()?));
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_add()?;
        loop {
            let op = match self.token {
                Token::Shl => BinOp::Shl,
                Token::Shr => BinOp::Shr,
                _ => break,
            };
            self.advance()?;
            left = Ast::Bin(op, Box::new(left), Box::new(self.parse_add()?));
        }
        Ok(left)
    }

    fn parse_add(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_mul()?;
        loop {
            let op = match self.token {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance()?;
            left = Ast::Bin(op, Box::new(left), Box::new(self.parse_mul()?));
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Ast, CompileError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.token {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                Token::SlashSlash => BinOp::FloorDiv,
                Token::Percent => BinOp::Mod,
                _ => break,
            };
            self.advance()?;
            left = Ast::Bin(op, Box::new(left), Box::new(self.parse_unary()?));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Ast, CompileError> {
        match self.token {
            Token::Plus => {
                self.advance()?;
                self.descend(Self::parse_unary)
            }
            Token::Minus => {
                self.advance()?;
                Ok(Ast::Neg(Box::new(self.descend(Self::parse_unary)?)))
            }
            Token::Tilde => {
                self.advance()?;
                Ok(Ast::BitNot(Box::new(self.descend(Self::parse_unary)?)))
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<Ast, CompileError> {
        let base = self.parse_postfix()?;
        if matches!(self.token, Token::StarStar) {
            self.advance()?;
            let exp = self.descend(Self::parse_unary)?;
            return Ok(Ast::Bin(BinOp::Pow, Box::new(base), Box::new(exp)));
        }
        Ok(base)
    }

    fn parse_postfix(&mut self) -> Result<Ast, CompileError> {
        let mut expr = self.parse_atom()?;
        loop {
            match &self.token {
                Token::LBracket => {
                    self.advance()?;
                    expr = self.parse_subscript(expr)?;
                }
                Token::Dot => {
                    self.advance()?;
                    let Token::Ident(attr) = self.token.clone() else {
                        return Err(CompileError::Syntax("expected attribute name".into()));
                    };
                    self.advance()?;
                    let Some(idx) = swizzle_index(&attr) else {
                        return Err(CompileError::RequiresPython(format!(
                            "unsupported attribute '.{attr}'"
                        )));
                    };
                    expr = Ast::Attr(Box::new(expr), idx);
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_subscript(&mut self, target: Ast) -> Result<Ast, CompileError> {
        let mut start = None;
        let mut is_slice = false;
        if matches!(self.token, Token::Colon) {
            is_slice = true;
        } else {
            start = Some(Box::new(self.parse_expr()?));
            if matches!(self.token, Token::Colon) {
                is_slice = true;
            }
        }
        if !is_slice {
            if !matches!(self.token, Token::RBracket) {
                return Err(CompileError::Syntax("expected ']'".into()));
            }
            self.advance()?;
            return Ok(Ast::Index(Box::new(target), start.unwrap()));
        }
        self.advance()?; // consume first ':'
        let stop = if matches!(self.token, Token::Colon | Token::RBracket) {
            None
        } else {
            Some(Box::new(self.parse_expr()?))
        };
        let step = if matches!(self.token, Token::Colon) {
            self.advance()?;
            if matches!(self.token, Token::RBracket) {
                None
            } else {
                Some(Box::new(self.parse_expr()?))
            }
        } else {
            None
        };
        if !matches!(self.token, Token::RBracket) {
            return Err(CompileError::Syntax("expected ']'".into()));
        }
        self.advance()?;
        Ok(Ast::Slice {
            target: Box::new(target),
            start,
            stop,
            step,
        })
    }

    fn parse_self_access(&mut self) -> Result<Ast, CompileError> {
        let mut path = String::new();
        loop {
            match &self.token {
                Token::Dot => {
                    self.advance()?;
                    let Token::Ident(member) = self.token.clone() else {
                        return Err(CompileError::Syntax(
                            "expected attribute after 'self.'".into(),
                        ));
                    };
                    self.advance()?;
                    if member.starts_with('_') || matches!(self.token, Token::LParen) {
                        return Err(CompileError::RequiresPython(format!(
                            "attribute or method 'self.{member}' requires Python"
                        )));
                    }
                    if !path.is_empty() {
                        path.push('.');
                    }
                    path.push_str(&member);
                }
                Token::LBracket => {
                    self.advance()?;
                    match self.token.clone() {
                        Token::Str(key) => {
                            self.advance()?;
                            if !matches!(self.token, Token::RBracket) {
                                return Err(CompileError::Syntax("expected ']'".into()));
                            }
                            self.advance()?;
                            let escaped = key.replace('\\', "\\\\").replace('"', "\\\"");
                            path.push_str(&format!("[\"{escaped}\"]"));
                        }
                        _ => {
                            let target = if let Some(len) = known_vec_len(&path) {
                                self.self_vec_ast(&path, len)
                            } else if !path.is_empty() {
                                Ast::SelfSlot(self.intern_self_path(path))
                            } else {
                                return Err(CompileError::RequiresPython("dynamic self property key".into()));
                            };
                            return self.parse_subscript(target);
                        }
                    }
                }
                _ => break,
            }
        }
        if path.is_empty() {
            return Err(CompileError::RequiresPython(
                "bare 'self' reference requires Python".into(),
            ));
        }
        if let Some(len) = known_vec_len(&path) {
            return Ok(self.self_vec_ast(&path, len));
        }
        let slot = self.intern_self_path(path);
        Ok(Ast::SelfSlot(slot))
    }

    fn self_vec_ast(&mut self, path: &str, len: usize) -> Ast {
        let items = (0..len)
            .map(|i| Ast::SelfSlot(self.intern_self_path(format!("{path}[{i}]"))))
            .collect();
        Ast::Seq(items, false)
    }

    fn parse_atom(&mut self) -> Result<Ast, CompileError> {
        match self.token.clone() {
            Token::Str(text) => {
                self.advance()?;
                Ok(Ast::Text(text))
            }
            Token::Number(v) => {
                self.advance()?;
                Ok(Ast::Const(v))
            }
            Token::LParen => {
                self.advance()?;
                if matches!(self.token, Token::RParen) {
                    self.advance()?;
                    return Ok(Ast::Seq(Vec::new(), false));
                }
                let first = self.parse_expr()?;
                if matches!(self.token, Token::Comma) {
                    let mut items = vec![first];
                    while matches!(self.token, Token::Comma) {
                        self.advance()?;
                        if matches!(self.token, Token::RParen) {
                            break;
                        }
                        items.push(self.parse_expr()?);
                    }
                    if !matches!(self.token, Token::RParen) {
                        return Err(CompileError::Syntax("expected closing parenthesis".into()));
                    }
                    self.advance()?;
                    return Ok(Ast::Seq(items, false));
                }
                if !matches!(self.token, Token::RParen) {
                    return Err(CompileError::Syntax("expected closing parenthesis".into()));
                }
                self.advance()?;
                Ok(first)
            }
            Token::LBracket => {
                self.advance()?;
                let mut items = Vec::new();
                if !matches!(self.token, Token::RBracket) {
                    loop {
                        items.push(self.parse_expr()?);
                        if matches!(self.token, Token::Comma) {
                            self.advance()?;
                            if matches!(self.token, Token::RBracket) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                if !matches!(self.token, Token::RBracket) {
                    return Err(CompileError::Syntax("expected ']'".into()));
                }
                self.advance()?;
                Ok(Ast::Seq(items, true))
            }
            Token::Ident(name) => {
                if let Some(index) = self.names.iter().rposition(|item| item == &name) {
                    self.advance()?;
                    return Ok(if index == 0 {
                        Ast::Frame
                    } else {
                        Ast::Var((index - 1) as u32)
                    });
                }
                if name == "self" && self.allow_self {
                    self.advance()?;
                    return self.parse_self_access();
                }
                if is_python_only_ident(&name) {
                    return Err(CompileError::RequiresPython(format!(
                        "'{name}' requires the Python runtime"
                    )));
                }
                if name == "math" {
                    self.advance()?;
                    if !matches!(self.token, Token::Dot) {
                        return Err(CompileError::RequiresPython(
                            "bare 'math' module reference".into(),
                        ));
                    }
                    self.advance()?;
                    let Token::Ident(member) = self.token.clone() else {
                        return Err(CompileError::Syntax("expected member after 'math.'".into()));
                    };
                    if let Some(c) = math_const(&member) {
                        self.advance()?;
                        return Ok(Ast::Const(c));
                    }
                    let (args, _) = self.parse_call_args()?;
                    return make_builtin(&member, args, true);
                }
                if name == "noise" {
                    self.advance()?;
                    if !matches!(self.token, Token::Dot) {
                        return Err(CompileError::RequiresPython(
                            "bare 'noise' module reference".into(),
                        ));
                    }
                    self.advance()?;
                    let Token::Ident(member) = self.token.clone() else {
                        return Err(CompileError::Syntax(
                            "expected member after 'noise.'".into(),
                        ));
                    };
                    let (args, _) = self.parse_call_args()?;
                    return make_noise_call(&member, args);
                }
                if let Some(c) = builtin_const(&name) {
                    self.advance()?;
                    return Ok(Ast::Const(c));
                }
                let (args, trailing_comma) = self.parse_call_args()?;
                make_builtin(&name, args, trailing_comma)
            }
            Token::Semi => Err(CompileError::RequiresPython(
                "multi-statement Python expressions are not supported".into(),
            )),
            _ => Err(CompileError::Syntax("expected expression".into())),
        }
    }

    fn parse_call_args(&mut self) -> Result<(Vec<CallArg>, bool), CompileError> {
        self.advance()?;
        if !matches!(self.token, Token::LParen) {
            return Err(CompileError::Syntax("expected function arguments".into()));
        }
        self.advance()?;
        let mut args = Vec::new();
        if matches!(self.token, Token::RParen) {
            self.advance()?;
            return Ok((args, false));
        }
        let mut keyword_seen = false;
        loop {
            if let Token::Ident(kw) = self.token.clone() {
                let saved_pos = self.lexer.pos;
                let saved_tok = self.token.clone();
                self.advance()?;
                if matches!(self.token, Token::Assign) {
                    self.advance()?;
                    keyword_seen = true;
                    args.push(CallArg::Kw(kw, self.parse_expr()?));
                } else {
                    if keyword_seen {
                        return Err(CompileError::Syntax("positional argument after keyword".into()));
                    }
                    self.lexer.pos = saved_pos;
                    self.token = saved_tok;
                    args.push(CallArg::Pos(self.parse_expr()?));
                }
            } else {
                if keyword_seen {
                    return Err(CompileError::Syntax("positional argument after keyword".into()));
                }
                args.push(CallArg::Pos(self.parse_expr()?));
            }
            match self.token {
                Token::Comma => {
                    self.advance()?;
                    if matches!(self.token, Token::RParen) {
                        self.advance()?;
                        return Ok((args, true));
                    }
                }
                Token::RParen => {
                    self.advance()?;
                    return Ok((args, false));
                }
                _ => {
                    return Err(CompileError::Syntax(
                        "invalid function argument list".into(),
                    ));
                }
            }
        }
    }
}

fn math_const(name: &str) -> Option<f64> {
    match name {
        "pi" => Some(std::f64::consts::PI),
        "e" => Some(std::f64::consts::E),
        "tau" => Some(std::f64::consts::TAU),
        "inf" => Some(f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    }
}

fn builtin_const(name: &str) -> Option<f64> {
    match name {
        "True" => Some(1.0),
        "False" => Some(0.0),
        _ => math_const(name),
    }
}

fn make_noise_call(name: &str, args: Vec<CallArg>) -> Result<Ast, CompileError> {
    let mut pos_args = Vec::new();
    let mut basis = None;
    let mut amp: Option<Ast> = None;
    let mut freq: Option<Ast> = None;
    for arg in args {
        match arg {
            CallArg::Pos(e) => pos_args.push(e),
            CallArg::Kw(k, Ast::Text(v)) if k == "noise_basis" && name != "random" && basis.is_none() => {
                basis = Some(parse_noise_basis(&v)?);
            }
            CallArg::Kw(k, e) if k == "amplitude_scale" && name == "turbulence" && amp.is_none() => amp = Some(e),
            CallArg::Kw(k, e) if k == "frequency_scale" && name == "turbulence" && freq.is_none() => freq = Some(e),
            _ => {
                return Err(CompileError::Syntax(format!(
                    "invalid argument to noise.{name}"
                )));
            }
        }
    }
    if name == "noise" && pos_args.len() == 2 && basis.is_none()
        && let Some(Ast::Text(text)) = pos_args.last()
    {
        basis = Some(parse_noise_basis(text)?);
        pos_args.pop();
    }
    let basis = basis.unwrap_or_default();
    match (name, pos_args.len()) {
        ("random", 0) => Ok(Ast::NoiseRandom),
        ("noise", 1) => {
            let mut it = pos_args.into_iter();
            Ok(Ast::Noise1(basis, Box::new(it.next().unwrap())))
        }
        ("turbulence", 3) => {
            let mut it = pos_args.into_iter();
            Ok(Ast::NoiseTurb {
                basis,
                pos: Box::new(it.next().unwrap()),
                oct: Box::new(it.next().unwrap()),
                hard: Box::new(it.next().unwrap()),
                amp: Box::new(amp.unwrap_or(Ast::Const(0.5))),
                freq: Box::new(freq.unwrap_or(Ast::Const(2.0))),
            })
        }
        ("fractal", 4) => {
            let mut it = pos_args.into_iter();
            Ok(Ast::NoiseFractal {
                basis,
                pos: Box::new(it.next().unwrap()),
                h: Box::new(it.next().unwrap()),
                lac: Box::new(it.next().unwrap()),
                oct: Box::new(it.next().unwrap()),
            })
        }
        _ => Err(CompileError::Syntax(format!(
            "unknown noise function or wrong argument count: noise.{name}"
        ))),
    }
}

fn parse_noise_basis(value: &str) -> Result<NoiseBasis, CompileError> {
    NoiseBasis::parse(value).ok_or_else(|| CompileError::Syntax(format!("unsupported noise_basis '{value}'")))
}

fn make_builtin(name: &str, raw_args: Vec<CallArg>, trailing_comma: bool) -> Result<Ast, CompileError> {
    let keywords: &[(&str, f64)] = match name {
        "int" => &[("base", 10.0)],
        "sum" => &[("start", 0.0)],
        "prod" => &[("start", 1.0)],
        "round" => &[("ndigits", 0.0)],
        "nextafter" => &[("steps", 1.0)],
        "isclose" => &[("rel_tol", 1e-9), ("abs_tol", 0.0)],
        _ => &[],
    };
    let required = if matches!(name, "nextafter" | "isclose") { 2 } else { 1 };
    let max_positional = match name {
        "prod" => 1,
        "isclose" => 2,
        _ => usize::MAX,
    };
    let mut args = Vec::with_capacity(raw_args.len());
    let mut named: [Option<Ast>; 2] = [None, None];
    for arg in raw_args {
        match arg {
            CallArg::Pos(e) if args.len() < max_positional => args.push(e),
            CallArg::Kw(k, e) => {
                let Some(i) = keywords.iter().position(|(key, _)| key == &k) else {
                    return Err(CompileError::Syntax(format!("unexpected keyword '{k}' to '{name}'")));
                };
                if named[i].is_some() || args.len() < required || args.len() > required + i {
                    return Err(CompileError::Syntax(format!("invalid keyword '{k}' to '{name}'")));
                }
                named[i] = Some(e);
            }
            _ => return Err(CompileError::Syntax(format!("too many positional arguments to '{name}'"))),
        }
    }
    if let Some(last) = named.iter().rposition(Option::is_some) {
        for (idx, (slot, &(_, default))) in named.into_iter().zip(keywords).take(last + 1).enumerate() {
            if args.len() <= required + idx {
                args.push(slot.unwrap_or(Ast::Const(default)));
            }
        }
    }
    let count = args.len();
    let intrinsic = match (name, count) {
        ("min", 1) if trailing_comma => Some(Intrinsic::Min),
        ("max", 1) if trailing_comma => Some(Intrinsic::Max),
        ("min", 1..) => return Ok(Ast::Min(args)),
        ("max", 1..) => return Ok(Ast::Max(args)),
        ("hypot", _) => return Ok(Ast::Hypot(args)),
        ("bool" | "int" | "float", 0) => return Ok(Ast::Const(0.0)),
        ("len", 1) => Some(Intrinsic::Len),
        ("float", 1) => Some(Intrinsic::Float),
        ("int", 1..=2) => Some(Intrinsic::Int),
        ("sum", 1..=2) => Some(Intrinsic::Sum),
        ("fsum", 1) => Some(Intrinsic::Fsum),
        ("prod", 1..=2) => Some(Intrinsic::Prod),
        ("dist", 2) => Some(Intrinsic::Dist),
        ("sumprod", 2) => Some(Intrinsic::Sumprod),
        ("gcd", _) => Some(Intrinsic::Gcd),
        ("lcm", _) => Some(Intrinsic::Lcm),
        ("factorial", 1) => Some(Intrinsic::Factorial),
        ("comb", 2) => Some(Intrinsic::Comb),
        ("perm", 1..=2) => Some(Intrinsic::Perm),
        ("frexp", 1) => Some(Intrinsic::Frexp),
        ("modf", 1) => Some(Intrinsic::Modf),
        ("nextafter", 2..=3) => Some(Intrinsic::Nextafter),
        ("isclose", 2..=4) => Some(Intrinsic::Isclose),
        _ => None,
    };
    if let Some(fun) = intrinsic {
        return Ok(Ast::Intrinsic(fun, args));
    }
    if count == 1 {
        let f = match name {
            "radians" => Some(Func1::Radians),
            "degrees" => Some(Func1::Degrees),
            "abs" | "fabs" => Some(Func1::Abs),
            "floor" => Some(Func1::Floor),
            "ceil" => Some(Func1::Ceil),
            "trunc" => Some(Func1::Trunc),
            "round" => Some(Func1::Round),
            "bool" => Some(Func1::Bool),
            "erf" => Some(Func1::Erf),
            "erfc" => Some(Func1::Erfc),
            "gamma" => Some(Func1::Gamma),
            "lgamma" => Some(Func1::Lgamma),
            "isnormal" => Some(Func1::IsNormal),
            "issubnormal" => Some(Func1::IsSubnormal),
            "signbit" => Some(Func1::Signbit),
            "ulp" => Some(Func1::Ulp),
            "isqrt" => Some(Func1::Isqrt),
            "sin" => Some(Func1::Sin),
            "cos" => Some(Func1::Cos),
            "tan" => Some(Func1::Tan),
            "asin" => Some(Func1::Asin),
            "acos" => Some(Func1::Acos),
            "atan" => Some(Func1::Atan),
            "sinh" => Some(Func1::Sinh),
            "cosh" => Some(Func1::Cosh),
            "tanh" => Some(Func1::Tanh),
            "asinh" => Some(Func1::Asinh),
            "acosh" => Some(Func1::Acosh),
            "atanh" => Some(Func1::Atanh),
            "exp" => Some(Func1::Exp),
            "exp2" => Some(Func1::Exp2),
            "expm1" => Some(Func1::Expm1),
            "log" => Some(Func1::Log),
            "log2" => Some(Func1::Log2),
            "log10" => Some(Func1::Log10),
            "log1p" => Some(Func1::Log1p),
            "sqrt" => Some(Func1::Sqrt),
            "cbrt" => Some(Func1::Cbrt),
            "clamp" if !trailing_comma => Some(Func1::Clamp01),
            "isfinite" => Some(Func1::IsFinite),
            "isinf" => Some(Func1::IsInf),
            "isnan" => Some(Func1::IsNan),
            _ => None,
        };
        if let Some(f) = f {
            return Ok(Ast::Func1(f, Box::new(args.into_iter().next().unwrap())));
        }
    } else if count == 2 {
        let f = match name {
            "atan2" => Some(Func2::Atan2),
            "log" => Some(Func2::LogBase),
            "pow" => Some(Func2::Pow),
            "fmod" => Some(Func2::Fmod),
            "remainder" => Some(Func2::Remainder),
            "copysign" => Some(Func2::Copysign),
            "round" => Some(Func2::RoundN),
            "fmax" => Some(Func2::Fmax),
            "fmin" => Some(Func2::Fmin),
            "ldexp" => Some(Func2::Ldexp),
            _ => None,
        };
        if let Some(f) = f {
            let mut it = args.into_iter();
            return Ok(Ast::Func2(
                f,
                Box::new(it.next().unwrap()),
                Box::new(it.next().unwrap()),
            ));
        }
    } else if count == 3 {
        let f = match name {
            "lerp" => Some(Func3::Lerp),
            "clamp" => Some(Func3::Clamp),
            "smoothstep" => Some(Func3::Smoothstep),
            "fma" => Some(Func3::Fma),
            _ => None,
        };
        if let Some(f) = f {
            let mut it = args.into_iter();
            return Ok(Ast::Func3(
                f,
                Box::new(it.next().unwrap()),
                Box::new(it.next().unwrap()),
                Box::new(it.next().unwrap()),
            ));
        }
    }
    Err(CompileError::Syntax(
        "unknown function or wrong argument count".into(),
    ))
}
