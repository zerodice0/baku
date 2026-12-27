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

mod format;
mod intrinsics;
mod machine;
use intrinsics::{Intrinsic, exact_integer, round_digits};
use machine::{CallSite, Closure, Function};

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
    functions: Vec<Function>,
    sites: Vec<CallSite>,
    self_paths: Vec<String>,
    scalar_only: bool,
    reads_frame: bool,
    max_stack: usize,
    local_count: u16,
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
        Self::compile_in_namespace(expression, names, allow_self, enforce_dna_len, true)
    }

    pub(crate) fn compile_blender(expression: &str, names: &[String], allow_self: bool) -> Result<Self, CompileError> {
        Self::compile_in_namespace(expression, names, allow_self, true, false)
    }

    fn compile_in_namespace(
        expression: &str,
        names: &[String],
        allow_self: bool,
        enforce_dna_len: bool,
        math_module: bool,
    ) -> Result<Self, CompileError> {
        let byte_limit = if enforce_dna_len { MAX_EXPRESSION_BYTES } else { MAX_VM_EXPRESSION_BYTES };
        if expression.len() > byte_limit {
            return Err(CompileError::Syntax(
                "expression exceeds length limit".into(),
            ));
        }
        let mut parser = Parser::new(expression, names, allow_self, math_module)?;
        let ast = parser.parse_expr()?;
        if !matches!(parser.token, Token::Eof) {
            if matches!(parser.token, Token::Semi) {
                return Err(CompileError::RequiresPython(
                    "multi-statement Python expressions are not supported".into(),
                ));
            }
            return Err(CompileError::Syntax("unexpected trailing tokens".into()));
        }
        let local_count = parser.local_count;
        let self_paths = parser.self_paths;
        // A function object is never a driver result.
        if matches!(ast, Ast::Builtin(_)) {
            return Err(CompileError::Syntax("expected function arguments".into()));
        }
        let ast = fold_constants(ast);
        let mut compiler = Compiler {
            ops: Vec::with_capacity(16),
            consts: Vec::new(),
            texts: Vec::new(),
            functions: Vec::new(),
            sites: Vec::new(),
            scalar_only: true,
            depth: 0,
            max_depth: 0,
        };
        compiler.emit_expr(&ast);
        let reads_frame = compiler.ops.iter().any(|op| matches!(op, Op::LoadFrame));
        Ok(Self {
            ops: compiler.ops,
            consts: compiler.consts,
            texts: compiler.texts,
            functions: compiler.functions,
            sites: compiler.sites,
            self_paths,
            scalar_only: compiler.scalar_only,
            reads_frame,
            max_stack: compiler.max_depth.max(1),
            local_count,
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

    pub(crate) fn reads_frame(&self) -> bool { self.reads_frame }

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
        self.eval_inputs(frame, vars, &[], SelfInputs::Scalars(self_vals))
    }

    /// Evaluate with the Python types of `vars` (missing entries are `float`)
    /// and typed `self` values.
    pub(crate) fn eval_typed(
        &self, frame: f64, vars: &[f64], kinds: &[NumKind], self_vals: &[Val],
    ) -> Result<f64, EvalError> {
        self.eval_inputs(frame, vars, kinds, SelfInputs::Typed(self_vals))
    }

    fn eval_inputs(
        &self, frame: f64, vars: &[f64], kinds: &[NumKind], self_vals: SelfInputs<'_>,
    ) -> Result<f64, EvalError> {
        if self.scalar_only && self_vals.all_scalar() {
            if self.max_stack <= INLINE_STACK {
                let mut stack = [0.0f64; INLINE_STACK];
                self.eval_scalar(frame, vars, self_vals, &mut stack)
            } else {
                let mut stack = vec![0.0f64; self.max_stack];
                self.eval_scalar(frame, vars, self_vals, &mut stack)
            }
        } else {
            machine::evaluate(self, frame, vars, kinds, self_vals)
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
                Op::Const(i) | Op::ConstInt(i) => {
                    stack[sp] = consts[i as usize];
                    sp += 1;
                }
                Op::ConstBool(value) => {
                    stack[sp] = f64::from(value);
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
                | Op::BitNot
                | Op::Builtin(_)
                | Op::MakeFunc(_)
                | Op::Return
                | Op::Call(_)
                | Op::GetAttr(_)
                | Op::Undefined
                | Op::FormatValue(_)
                | Op::Concat(_)
                | Op::FreshLocal(_)
                | Op::NoneConst
                | Op::Is(_)
                | Op::BuildSeq(_, _)
                | Op::BuildSet(_)
                | Op::BuildDict(_)
                | Op::CompBegin
                | Op::CompAdd
                | Op::CompAddPair
                | Op::CompEnd(_)
                | Op::GetIter
                | Op::ForIter(_)
                | Op::Unpack(_)
                | Op::StoreLocal(_)
                | Op::LoadLocal(_)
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
            Self::Typed(values) => values.iter().all(|v| matches!(v, Val::Num(..))),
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
            Self::Scalars(values) => Val::float(values.get(i).copied().unwrap_or(0.0)),
            Self::Typed(values) => values.get(i).cloned().unwrap_or(Val::float(0.0)),
        }
    }
}

/// Values are owned only when constructed by the program; cloned text shares its buffer.
#[derive(Clone, Debug)]
pub(crate) enum Val {
    Num(f64, NumKind),
    Text(Arc<str>),
    Seq(Vec<Val>, bool), // true for lists, false for tuples and RNA vectors
    None,
    /// Members are unique.
    Set(Vec<Val>),
    /// Keys are unique and keep their insertion order.
    Dict(Vec<(Val, Val)>),
    /// Generators, `reversed`, `zip` and the other one-shot iterables.
    Iter(std::vec::IntoIter<Val>),
    Type(TypeTag),
    Builtin(&'static str),
    Func(Arc<Closure>),
    /// A bound method and its receiver.
    Method(Arc<Val>, &'static str),
}

/// The classes a driver expression can name or obtain from `type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypeTag {
    Float,
    Int,
    Bool,
    Str,
    List,
    Tuple,
    Set,
    Dict,
    Range,
    Type,
    NoneType,
    Function,
    BuiltinFunction,
}

impl TypeTag {
    fn name(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Str => "str",
            Self::List => "list",
            Self::Tuple => "tuple",
            Self::Set => "set",
            Self::Dict => "dict",
            Self::Range => "range",
            Self::Type => "type",
            Self::NoneType => "NoneType",
            Self::Function => "function",
            Self::BuiltinFunction => "builtin_function_or_method",
        }
    }

    /// The class a builtin name stands for.
    fn from_name(name: &str) -> Option<Self> {
        [
            Self::Float, Self::Int, Self::Bool, Self::Str, Self::List, Self::Tuple, Self::Set, Self::Dict,
            Self::Range, Self::Type,
        ]
        .into_iter()
        .find(|tag| tag.name() == name)
    }
}

fn unique(items: impl IntoIterator<Item = Val>) -> Vec<Val> {
    let mut set: Vec<Val> = Vec::new();
    for item in items {
        if !set.iter().any(|member| member.equal(&item)) {
            set.push(item);
        }
    }
    set
}

fn insert_pair(pairs: &mut Vec<(Val, Val)>, key: Val, value: Val) {
    match pairs.iter_mut().find(|(k, _)| k.equal(&key)) {
        Some(pair) => pair.1 = value,
        None => pairs.push((key, value)),
    }
}

impl Val {
    pub(crate) fn float(v: f64) -> Self {
        Self::Num(v, NumKind::Float)
    }

    fn int(v: f64) -> Self {
        Self::Num(v, NumKind::Int)
    }

    fn bool(v: bool) -> Self {
        Self::Num(f64::from(v), NumKind::Bool)
    }

    #[inline]
    fn is_truthy(&self) -> bool {
        match self {
            Self::Num(v, _) => *v != 0.0,
            Self::Seq(s, _) | Self::Set(s) => !s.is_empty(),
            Self::Dict(pairs) => !pairs.is_empty(),
            Self::Text(s) => !s.is_empty(),
            Self::None => false,
            Self::Iter(_) | Self::Type(_) | Self::Builtin(_) | Self::Func(_) | Self::Method(..) => true,
        }
    }

    /// The values a `for` loop visits.
    fn into_elements(self) -> Result<Vec<Self>, EvalError> {
        match self {
            Self::Seq(items, _) | Self::Set(items) => Ok(items),
            Self::Iter(items) => Ok(items.collect()),
            Self::Dict(pairs) => Ok(pairs.into_iter().map(|(key, _)| key).collect()),
            Self::Text(text) if text.len() <= MAX_VALUE_LEN => {
                Ok(text.chars().map(|c| Self::Text(c.to_string().into())).collect())
            }
            Self::Text(_) => Err(EvalError::Limit),
            Self::Num(..) | Self::None | Self::Type(_) | Self::Builtin(_) | Self::Func(_) | Self::Method(..) => {
                Err(EvalError::Type)
            }
        }
    }

    #[inline]
    fn as_num(&self) -> Result<f64, EvalError> {
        match self {
            Self::Num(v, _) => Ok(*v),
            _ => Err(EvalError::Type),
        }
    }

    fn number(&self) -> Result<(f64, NumKind), EvalError> {
        match self {
            Self::Num(v, kind) => Ok((*v, *kind)),
            _ => Err(EvalError::Type),
        }
    }

    /// The Python type of a number, `float` for everything else.
    fn kind(&self) -> NumKind {
        match self {
            Self::Num(_, kind) => *kind,
            _ => NumKind::Float,
        }
    }

    /// The `is` operator: identity of singletons, classes and functions.
    fn is_same(&self, rhs: &Self) -> bool {
        match (self, rhs) {
            (Self::None, Self::None) => true,
            (Self::Type(a), Self::Type(b)) => a == b,
            (Self::Builtin(a), Self::Builtin(b)) => a == b,
            (Self::Func(a), Self::Func(b)) => Arc::ptr_eq(a, b),
            (Self::Num(a, NumKind::Bool), Self::Num(b, NumKind::Bool)) => a == b,
            _ => false,
        }
    }

    fn len(&self) -> Result<usize, EvalError> {
        match self {
            Self::Seq(items, _) | Self::Set(items) => Ok(items.len()),
            Self::Dict(pairs) => Ok(pairs.len()),
            Self::Text(text) => Ok(text.chars().count()),
            _ => Err(EvalError::Type),
        }
    }

    fn items(&self) -> Result<&[Self], EvalError> {
        match self {
            Self::Seq(items, _) | Self::Set(items) => Ok(items),
            Self::Iter(items) => Ok(items.as_slice()),
            _ => Err(EvalError::Type),
        }
    }

    fn equal(&self, rhs: &Self) -> bool {
        match (self, rhs) {
            (Self::Num(a, _), Self::Num(b, _)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Type(_) | Self::Builtin(_) | Self::Func(_), _) => self.is_same(rhs),
            (Self::Seq(a, al), Self::Seq(b, bl)) => {
                al == bl && a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.equal(b))
            }
            (Self::Set(a), Self::Set(b)) => a.len() == b.len() && a.iter().all(|a| b.iter().any(|b| a.equal(b))),
            (Self::Dict(a), Self::Dict(b)) => {
                a.len() == b.len()
                    && a.iter().all(|(key, value)| b.iter().any(|(k, v)| key.equal(k) && value.equal(v)))
            }
            (Self::None, Self::None) => true,
            _ => false,
        }
    }

    fn order(&self, rhs: &Self) -> Result<Option<Ordering>, EvalError> {
        Ok(match (self, rhs) {
            (Self::Num(a, _), Self::Num(b, _)) => a.partial_cmp(b),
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
        Val::Seq(items, _) | Val::Set(items) => Ok(extremum(items, cmp)?.clone()),
        Val::Iter(items) => Ok(extremum(items.as_slice(), cmp)?.clone()),
        Val::Dict(pairs) => {
            let (first, rest) = pairs.split_first().ok_or(EvalError::Math)?;
            rest.iter().try_fold(&first.0, |best, (key, _)| -> Result<_, EvalError> {
                Ok(if key.compare(cmp, best)? { key } else { best })
            }).cloned()
        }
        Val::Text(text) => {
            let best = if cmp == CmpOp::Gt { text.chars().max() } else { text.chars().min() }
                .ok_or(EvalError::Math)?;
            Ok(Val::Text(best.to_string().into()))
        }
        _ => Err(EvalError::Type),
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
    ConstInt(u32),
    ConstBool(bool),
    Builtin(&'static str),
    MakeFunc(u16),
    Return,
    Call(u16),
    GetAttr(&'static str),
    /// A name that is not visible where it is read.
    Undefined,
    FormatValue(Option<char>),
    Concat(u16),
    FreshLocal(u16),
    Text(u32),
    ConstZero,
    ConstOne,
    LoadFrame,
    LoadVar(u32),
    LoadSelf(u32),
    Tuck,
    Pop,
    NoneConst,
    Is(bool),
    BuildSet(u16),
    BuildDict(u16),
    CompBegin,
    CompAdd,
    CompAddPair,
    CompEnd(CompKind),
    GetIter,
    ForIter(u32),
    Unpack(u16),
    StoreLocal(u16),
    LoadLocal(u16),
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
    Is,
    IsNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompKind {
    List,
    Set,
    Dict,
    Gen,
}

/// Python type of a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumKind {
    Float,
    Int,
    Bool,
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

/// Python's arithmetic type: `float` if either side is one, else `int`.
fn join_kind(a: NumKind, b: NumKind) -> NumKind {
    if a == NumKind::Float || b == NumKind::Float { NumKind::Float } else { NumKind::Int }
}

fn is_bitwise(op: BinOp) -> bool {
    matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr)
}

fn typed_bin(op: BinOp, (a, ak): (f64, NumKind), (b, bk): (f64, NumKind)) -> Result<(f64, NumKind), EvalError> {
    let kind = if is_bitwise(op) {
        if ak == NumKind::Float || bk == NumKind::Float {
            return Err(EvalError::Type);
        }
        let logical = !matches!(op, BinOp::Shl | BinOp::Shr);
        if logical && ak == NumKind::Bool && bk == NumKind::Bool { NumKind::Bool } else { NumKind::Int }
    } else if op == BinOp::Div || op == BinOp::Pow && b < 0.0 {
        NumKind::Float
    } else {
        join_kind(ak, bk)
    };
    Ok((eval_bin(op, a, b)?, kind))
}

fn apply_func1(f: Func1, value: &Val) -> Result<Val, EvalError> {
    if f == Func1::Bool {
        return Ok(Val::bool(value.is_truthy()));
    }
    let (a, kind) = value.number()?;
    let kind = match f {
        Func1::Abs => join_kind(kind, NumKind::Int),
        Func1::Floor | Func1::Ceil | Func1::Trunc | Func1::Round | Func1::Isqrt => NumKind::Int,
        Func1::IsFinite | Func1::IsInf | Func1::IsNan | Func1::IsNormal | Func1::IsSubnormal | Func1::Signbit => {
            NumKind::Bool
        }
        _ => NumKind::Float,
    };
    Ok(Val::Num(eval_func1(f, a)?, kind))
}

fn apply_func2(f: Func2, a: &Val, b: &Val) -> Result<Val, EvalError> {
    let (a, kind) = a.number()?;
    let kind = if f == Func2::RoundN { join_kind(kind, NumKind::Int) } else { NumKind::Float };
    Ok(Val::Num(eval_func2(f, a, b.as_num()?)?, kind))
}

fn apply_func3(f: Func3, a: &Val, b: &Val, c: &Val) -> Result<Val, EvalError> {
    Ok(Val::float(eval_func3(f, a.as_num()?, b.as_num()?, c.as_num()?)?))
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

struct CompFor {
    slots: Vec<u16>,
    unpack: bool,
    iter: Ast,
    conditions: Vec<Ast>,
}

/// Names bound by one `for` clause, and whether the target is a tuple.
type Target = (Vec<String>, bool);

struct LambdaAst {
    positional: Vec<String>,
    positional_defaults: usize,
    vararg: bool,
    keyword_only: Vec<(String, bool)>,
    kwarg: bool,
    /// Positional defaults followed by keyword-only ones.
    defaults: Vec<Ast>,
    slots: std::ops::Range<u16>,
    captures: Vec<u16>,
    body: Ast,
}

/// A piece of an f-string.
enum FAst {
    Literal(String),
    Field { value: Box<Ast>, conversion: Option<char>, spec: Vec<FAst> },
}

enum Ast {
    Const(f64),
    /// An integer or boolean constant.
    Typed(f64, NumKind),
    Builtin(&'static str),
    Lambda(Box<LambdaAst>),
    Call { callee: Box<Ast>, args: Vec<Ast>, keywords: Vec<(String, Ast)> },
    Attribute(Box<Ast>, &'static str),
    FString(Vec<FAst>),
    Undefined,
    NoneConst,
    Local(u16),
    Set(Vec<Ast>),
    Dict(Vec<(Ast, Ast)>),
    Comp {
        kind: CompKind,
        element: Box<Ast>,
        value: Option<Box<Ast>>,
        clauses: Vec<CompFor>,
    },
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

fn constant_of(ast: &Ast) -> Option<(f64, NumKind)> {
    match ast {
        Ast::Const(v) => Some((*v, NumKind::Float)),
        Ast::Typed(v, kind) => Some((*v, *kind)),
        _ => None,
    }
}

fn constant((value, kind): (f64, NumKind)) -> Ast {
    match kind {
        NumKind::Float => Ast::Const(value),
        _ => Ast::Typed(value, kind),
    }
}

fn fold_constants(ast: Ast) -> Ast {
    match ast {
        Ast::Neg(a) => {
            let a = fold_constants(*a);
            if let Some((v, kind)) = constant_of(&a)
                && let Ok(r) = finish1(-v, v)
            {
                return constant((r, join_kind(kind, NumKind::Int)));
            }
            Ast::Neg(Box::new(a))
        }
        Ast::BitNot(a) => {
            let a = fold_constants(*a);
            if let Some((v, kind)) = constant_of(&a)
                && kind != NumKind::Float
                && v.is_finite()
            {
                return Ast::Typed((!(v.trunc() as i64)) as f64, NumKind::Int);
            }
            Ast::BitNot(Box::new(a))
        }
        Ast::Not(a) => {
            let a = fold_constants(*a);
            if let Some((v, _)) = constant_of(&a) {
                return Ast::Typed(f64::from(v == 0.0), NumKind::Bool);
            }
            Ast::Not(Box::new(a))
        }
        Ast::Bin(op, a, b) => {
            let a = fold_constants(*a);
            let b = fold_constants(*b);
            if let (Some(x), Some(y)) = (constant_of(&a), constant_of(&b))
                && let Ok(r) = typed_bin(op, x, y)
            {
                return constant(r);
            }
            Ast::Bin(op, Box::new(a), Box::new(b))
        }
        Ast::Func1(f, a) => {
            let a = fold_constants(*a);
            if let Some((x, kind)) = constant_of(&a)
                && let Ok(r) = apply_func1(f, &Val::Num(x, kind))
                && let Ok(r) = r.number()
            {
                return constant(r);
            }
            Ast::Func1(f, Box::new(a))
        }
        Ast::Func2(f, a, b) => {
            let a = fold_constants(*a);
            let b = fold_constants(*b);
            if let (Some((x, xk)), Some((y, yk))) = (constant_of(&a), constant_of(&b))
                && let Ok(r) = apply_func2(f, &Val::Num(x, xk), &Val::Num(y, yk))
                && let Ok(r) = r.number()
            {
                return constant(r);
            }
            Ast::Func2(f, Box::new(a), Box::new(b))
        }
        Ast::Func3(f, a, b, c) => {
            let a = fold_constants(*a);
            let b = fold_constants(*b);
            let c = fold_constants(*c);
            if let (Some((x, _)), Some((y, _)), Some((z, _))) = (constant_of(&a), constant_of(&b), constant_of(&c))
                && let Ok(r) = eval_func3(f, x, y, z)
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
            if let Some((c, _)) = constant_of(&cond) {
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
    functions: Vec<Function>,
    sites: Vec<CallSite>,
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
            | Op::JumpIfTrueKeep(d)
            | Op::ForIter(d) => *d = t,
            _ => unreachable!(),
        }
    }

    fn emit_const(&mut self, v: f64) {
        if v.to_bits() == 0.0f64.to_bits() {
            self.emit(Op::ConstZero);
        } else if v.to_bits() == 1.0f64.to_bits() {
            self.emit(Op::ConstOne);
        } else {
            let idx = self.intern_const(v);
            self.emit(Op::Const(idx));
        }
        self.push_depth(1);
    }

    fn intern_const(&mut self, v: f64) -> u32 {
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
        idx as u32
    }

    fn emit_typed(&mut self, v: f64, kind: NumKind) {
        match kind {
            NumKind::Float => return self.emit_const(v),
            NumKind::Int => {
                let idx = self.intern_const(v);
                self.emit(Op::ConstInt(idx));
            }
            NumKind::Bool => {
                self.emit(Op::ConstBool(v != 0.0));
            }
        }
        self.push_depth(1);
    }

    fn emit_text(&mut self, text: &str) {
        self.scalar_only = false;
        let index = self.texts.len() as u32;
        self.texts.push(Arc::from(text));
        self.emit(Op::Text(index));
        self.push_depth(1);
    }

    fn emit_fstring(&mut self, parts: &[FAst]) {
        self.scalar_only = false;
        for part in parts {
            match part {
                FAst::Literal(text) => self.emit_text(text),
                FAst::Field { value, conversion, spec } => {
                    self.emit_expr(value);
                    self.emit_fstring(spec);
                    self.emit(Op::FormatValue(*conversion));
                    self.depth -= 1;
                }
            }
        }
        self.emit(Op::Concat(parts.len() as u16));
        if parts.is_empty() {
            self.push_depth(1);
        } else {
            self.depth -= parts.len() - 1;
        }
    }

    fn emit_lambda(&mut self, lambda: &LambdaAst) {
        self.scalar_only = false;
        for default in &lambda.defaults {
            self.emit_expr(default);
        }
        let skip = self.emit(Op::Jump(0));
        let entry = self.ops.len() as u32;
        let depth = std::mem::replace(&mut self.depth, 0);
        self.emit_expr(&lambda.body);
        self.emit(Op::Return);
        self.depth = depth;
        let after = self.ops.len();
        self.patch_jump(skip, after);
        let index = self.functions.len() as u16;
        self.functions.push(Function {
            entry,
            positional: lambda.positional.iter().map(|name| Arc::from(name.as_str())).collect(),
            positional_defaults: lambda.positional_defaults,
            vararg: lambda.vararg,
            keyword_only: lambda.keyword_only.iter()
                .map(|(name, default)| (Arc::from(name.as_str()), *default))
                .collect(),
            kwarg: lambda.kwarg,
            slots: lambda.slots.clone(),
            captures: lambda.captures.clone(),
        });
        self.emit(Op::MakeFunc(index));
        self.depth -= lambda.defaults.len();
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
            ChainCmp::Is | ChainCmp::IsNot => {
                self.scalar_only = false;
                self.emit(Op::Is(op == ChainCmp::IsNot));
            }
        }
        self.depth -= 1;
    }

    fn emit_clause(&mut self, clauses: &[CompFor], element: &Ast, value: Option<&Ast>) {
        let Some((clause, rest)) = clauses.split_first() else { return };
        self.emit_expr(&clause.iter);
        self.emit(Op::GetIter);
        let start = self.emit(Op::ForIter(0));
        self.push_depth(1);
        if clause.unpack {
            self.emit(Op::Unpack(clause.slots.len() as u16));
            self.depth -= 1;
            self.push_depth(clause.slots.len());
        }
        for &slot in &clause.slots {
            self.emit(Op::StoreLocal(slot));
            self.depth -= 1;
        }
        for condition in &clause.conditions {
            self.emit_expr(condition);
            self.emit(Op::JumpIfFalsePop(start as u32));
            self.depth -= 1;
        }
        if !rest.is_empty() {
            self.emit_clause(rest, element, value);
        } else if let Some(value) = value {
            self.emit_expr(element);
            self.emit_expr(value);
            self.emit(Op::CompAddPair);
            self.depth -= 2;
        } else {
            self.emit_expr(element);
            self.emit(Op::CompAdd);
            self.depth -= 1;
        }
        self.emit(Op::Jump(start as u32));
        let exit = self.ops.len();
        self.patch_jump(start, exit);
        self.depth -= 1;
    }

    fn emit_expr(&mut self, ast: &Ast) {
        match ast {
            Ast::Const(v) => self.emit_const(*v),
            Ast::Typed(v, kind) => self.emit_typed(*v, *kind),
            Ast::Builtin(name) => {
                self.scalar_only = false;
                self.emit(Op::Builtin(*name));
                self.push_depth(1);
            }
            Ast::Lambda(lambda) => self.emit_lambda(lambda),
            Ast::Call { callee, args, keywords } => {
                self.scalar_only = false;
                self.emit_expr(callee);
                for arg in args {
                    self.emit_expr(arg);
                }
                for (_, value) in keywords {
                    self.emit_expr(value);
                }
                let index = self.sites.len() as u16;
                self.sites.push(CallSite {
                    positional: args.len() as u16,
                    keywords: keywords.iter().map(|(name, _)| Arc::from(name.as_str())).collect(),
                });
                self.emit(Op::Call(index));
                self.depth -= args.len() + keywords.len();
            }
            Ast::Attribute(target, name) => {
                self.scalar_only = false;
                self.emit_expr(target);
                self.emit(Op::GetAttr(*name));
            }
            Ast::FString(parts) => self.emit_fstring(parts),
            Ast::Undefined => {
                self.scalar_only = false;
                self.emit(Op::Undefined);
                self.push_depth(1);
            }
            Ast::NoneConst => {
                self.scalar_only = false;
                self.emit(Op::NoneConst);
                self.push_depth(1);
            }
            Ast::Local(slot) => {
                self.scalar_only = false;
                self.emit(Op::LoadLocal(*slot));
                self.push_depth(1);
            }
            Ast::Set(items) => {
                self.scalar_only = false;
                for item in items {
                    self.emit_expr(item);
                }
                self.emit(Op::BuildSet(items.len() as u16));
                self.depth -= items.len();
                self.push_depth(1);
            }
            Ast::Dict(pairs) => {
                self.scalar_only = false;
                for (key, value) in pairs {
                    self.emit_expr(key);
                    self.emit_expr(value);
                }
                self.emit(Op::BuildDict(pairs.len() as u16));
                self.depth -= 2 * pairs.len();
                self.push_depth(1);
            }
            Ast::Comp { kind, element, value, clauses } => {
                self.scalar_only = false;
                self.emit(Op::CompBegin);
                // Each run of a comprehension binds new variables.
                for &slot in clauses.iter().flat_map(|clause| &clause.slots) {
                    self.emit(Op::FreshLocal(slot));
                }
                self.emit_clause(clauses, element, value.as_deref());
                self.emit(Op::CompEnd(*kind));
                self.push_depth(1);
            }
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
                // Only the typed interpreter rejects `float` operands.
                self.scalar_only = false;
                self.emit_expr(a);
                self.emit(Op::BitNot);
            }
            Ast::Not(a) => {
                self.emit_expr(a);
                self.emit(Op::Not);
            }
            Ast::Bin(op, a, b) => {
                if is_bitwise(*op) {
                    self.scalar_only = false;
                }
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
            Ast::Text(text) => self.emit_text(text),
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
    Integer(f64),
    LBrace,
    RBrace,
    Str(String),
    FString(Vec<FPart>),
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

/// A piece of an f-string as lexed; replacement expressions stay as byte
/// ranges of the source so that the parser can read them in scope.
#[derive(Clone, Debug, PartialEq)]
enum FPart {
    Text(String),
    Field { start: usize, end: usize, conversion: Option<char>, spec: Vec<FPart> },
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
            return Ok(Token::Str(self.lex_string(byte, false)?));
        }
        if let Some(token) = self.lex_prefixed_string()? {
            return Ok(token);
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
            b'{' => Some(Token::LBrace),
            b'}' => Some(Token::RBrace),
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
                return Ok(Token::Integer(value));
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
                "leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers".into(),
            ));
        }
        let value = cleaned.parse::<f64>()
            .map_err(|_| CompileError::Syntax("invalid number".into()))?;
        Ok(if is_float { Token::Number(value) } else { Token::Integer(value) })
    }

    /// `f'..'`, `r'..'`, `u'..'` and `rf'..'`.
    fn lex_prefixed_string(&mut self) -> Result<Option<Token>, CompileError> {
        let Some(len) = (1..=2).find(|&n| matches!(self.peek(n), Some(b'"' | b'\''))) else {
            return Ok(None);
        };
        let mut prefix = [b' '; 2];
        prefix[..len].copy_from_slice(&self.bytes[self.pos..self.pos + len]);
        prefix.make_ascii_lowercase();
        let (format, raw) = match (&prefix, len) {
            (b"f ", 1) => (true, false),
            (b"r ", 1) => (false, true),
            (b"u ", 1) => (false, false),
            (b"rf" | b"fr", 2) => (true, true),
            _ => return Ok(None),
        };
        self.pos += len;
        let quote = self.bytes[self.pos];
        Ok(Some(if format {
            self.pos += 1;
            Token::FString(self.lex_fstring(quote, raw, false)?)
        } else {
            Token::Str(self.lex_string(quote, raw)?)
        }))
    }

    fn lex_string(&mut self, quote: u8, raw: bool) -> Result<String, CompileError> {
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek(0) {
            if b == quote {
                self.pos += 1;
                return Ok(out);
            }
            self.lex_char(&mut out, raw)?;
        }
        Err(CompileError::Syntax("unterminated string".into()))
    }

    /// One character or escape sequence of a string literal.
    fn lex_char(&mut self, out: &mut String, raw: bool) -> Result<(), CompileError> {
        let b = self.bytes[self.pos];
        if matches!(b, b'\n' | b'\r') {
            return Err(CompileError::Syntax("unterminated string".into()));
        }
        if b != b'\\' {
            out.push(self.string_char()?);
            return Ok(());
        }
        self.pos += 1;
        let Some(esc) = self.peek(0) else {
            return Err(CompileError::Syntax("unterminated string".into()));
        };
        if raw {
            out.push('\\');
            out.push(self.string_char()?);
            return Ok(());
        }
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
                out.push(self.string_char()?);
            }
        }
        Ok(())
    }

    /// The body of an f-string through its closing quote, or of a format spec
    /// up to (not including) the `}` that ends it.
    fn lex_fstring(&mut self, quote: u8, raw: bool, spec: bool) -> Result<Vec<FPart>, CompileError> {
        let invalid = |what: &str| CompileError::Syntax(format!("f-string: {what}"));
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            let b = self.peek(0).ok_or_else(|| invalid("unterminated string"))?;
            if b == quote {
                if spec {
                    return Err(invalid("expecting '}'"));
                }
                self.pos += 1;
                break;
            }
            match b {
                // A backslash does not escape a brace.
                b'\\' if matches!(self.peek(1), Some(b'{' | b'}')) => {
                    text.push('\\');
                    self.pos += 1;
                }
                b'{' if !spec && self.peek(1) == Some(b'{') => {
                    text.push('{');
                    self.pos += 2;
                }
                b'{' => {
                    self.pos += 1;
                    let mut debug = String::new();
                    let field = self.lex_field(quote, raw, &mut debug)?;
                    text.push_str(&debug);
                    if !text.is_empty() {
                        parts.push(FPart::Text(std::mem::take(&mut text)));
                    }
                    parts.push(field);
                }
                b'}' if spec => break,
                b'}' if self.peek(1) == Some(b'}') => {
                    text.push('}');
                    self.pos += 2;
                }
                b'}' => return Err(invalid("single '}' is not allowed")),
                _ => self.lex_char(&mut text, raw)?,
            }
        }
        if !text.is_empty() {
            parts.push(FPart::Text(text));
        }
        Ok(parts)
    }

    /// A replacement field after its `{`. The `=` form puts the source text
    /// into `debug`.
    fn lex_field(&mut self, quote: u8, raw: bool, debug: &mut String) -> Result<FPart, CompileError> {
        let invalid = |what: &str| CompileError::Syntax(format!("f-string: {what}"));
        let start = self.pos;
        let mut depth = 0usize;
        loop {
            let b = self.peek(0).ok_or_else(|| invalid("expecting '}'"))?;
            match b {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth > 0 => depth -= 1,
                b'"' | b'\'' => {
                    self.lex_string(b, false)?;
                    continue;
                }
                b'!' | b'<' | b'>' | b'=' if self.peek(1) == Some(b'=') => {
                    self.pos += 2;
                    continue;
                }
                b'}' | b':' | b'!' | b'=' if depth == 0 => break,
                _ => {}
            }
            self.pos += 1;
        }
        let end = self.pos;
        if self.bytes[start..end].iter().all(u8::is_ascii_whitespace) {
            return Err(invalid("empty expression is not allowed"));
        }
        let spaces = |lexer: &mut Self| {
            while lexer.peek(0).is_some_and(|b| b.is_ascii_whitespace()) {
                lexer.pos += 1;
            }
        };
        let self_documenting = self.peek(0) == Some(b'=');
        if self_documenting {
            self.pos += 1;
            spaces(self);
            let source = std::str::from_utf8(&self.bytes[start..self.pos])
                .map_err(|_| invalid("invalid character"))?;
            debug.push_str(source);
        }
        let mut conversion = None;
        if self.peek(0) == Some(b'!') {
            self.pos += 1;
            conversion = match self.peek(0) {
                Some(c @ (b's' | b'r' | b'a')) => Some(char::from(c)),
                _ => return Err(invalid("invalid conversion character")),
            };
            self.pos += 1;
            spaces(self);
        }
        let mut spec = Vec::new();
        let has_spec = self.peek(0) == Some(b':');
        if has_spec {
            self.pos += 1;
            spec = self.lex_fstring(quote, raw, true)?;
        }
        if self.peek(0) != Some(b'}') {
            return Err(invalid("expecting '}'"));
        }
        self.pos += 1;
        if self_documenting && conversion.is_none() && !has_spec {
            conversion = Some('r');
        }
        Ok(FPart::Field { start, end, conversion, spec })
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
    math_module: bool,
    self_paths: Vec<String>,
    depth: usize,
    /// Comprehension targets and parameters in scope, innermost last.
    locals: Vec<(String, u16)>,
    local_count: u16,
    /// Inside a `lambda` or a generator expression, where Python does not
    /// show the driver variables.
    restricted: bool,
    /// First slot of the innermost `lambda`, and the outer slots it reads.
    function_start: u16,
    captures: Vec<u16>,
}

fn is_python_only_ident(name: &str) -> bool {
    matches!(
        name,
        "bpy"
            | "import"
            | "from"
            | "__import__"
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
    fn new(src: &'a str, names: &'a [String], allow_self: bool, math_module: bool) -> Result<Self, CompileError> {
        let mut lexer = Lexer::new(src);
        let token = lexer.next_token()?;
        Ok(Self {
            lexer,
            token,
            names,
            allow_self,
            math_module,
            self_paths: Vec::new(),
            depth: 0,
            locals: Vec::new(),
            local_count: 0,
            restricted: false,
            function_start: 0,
            captures: Vec::new(),
        })
    }

    fn expect(&mut self, token: Token, what: &str) -> Result<(), CompileError> {
        if self.token != token {
            return Err(CompileError::Syntax(format!("expected {what}")));
        }
        self.advance()
    }

    /// Parses `for <target> ` and stops on `in`.
    fn comprehension_target(&mut self) -> Result<Target, CompileError> {
        self.advance()?;
        let parenthesized = matches!(self.token, Token::LParen);
        if parenthesized {
            self.advance()?;
        }
        let mut names = Vec::new();
        let mut unpack = false;
        loop {
            let Token::Ident(name) = self.token.clone() else {
                return Err(CompileError::Syntax("expected a loop variable".into()));
            };
            names.push(name);
            self.advance()?;
            if !matches!(self.token, Token::Comma) {
                break;
            }
            unpack = true;
            self.advance()?;
            if matches!(self.token, Token::In | Token::RParen) {
                break;
            }
        }
        if parenthesized {
            self.expect(Token::RParen, "')' after loop variables")?;
        }
        if !matches!(self.token, Token::In) {
            return Err(CompileError::Syntax("expected 'in'".into()));
        }
        Ok((names, unpack))
    }

    /// The loop targets when the bracketed expression starting at the current
    /// token is a comprehension. The element uses them before the source binds them.
    fn comprehension_targets(&mut self) -> Result<Option<Vec<Target>>, CompileError> {
        let (pos, token) = (self.lexer.pos, self.token.clone());
        let mut targets = Vec::new();
        let mut depth = 0usize;
        loop {
            match &self.token {
                Token::LParen | Token::LBracket | Token::LBrace => depth += 1,
                Token::RParen | Token::RBracket | Token::RBrace => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                Token::Comma if depth == 0 && targets.is_empty() => break,
                Token::Ident(name) if depth == 0 && name == "for" => {
                    targets.push(self.comprehension_target()?);
                }
                Token::Eof => break,
                _ => {}
            }
            self.advance()?;
        }
        self.lexer.pos = pos;
        self.token = token;
        Ok((!targets.is_empty()).then_some(targets))
    }

    /// Parses a comprehension through its `close` token.
    fn parse_comprehension(
        &mut self, mut kind: CompKind, targets: Vec<Target>, close: Token,
    ) -> Result<Ast, CompileError> {
        let outer = self.locals.len();
        let enclosing = self.restricted;
        // Everything but the first iterable of a generator expression runs
        // in the generator's own function.
        self.restricted |= kind == CompKind::Gen;
        let mut bindings = Vec::with_capacity(targets.len());
        for (names, unpack) in &targets {
            let slots: Vec<u16> = names.iter().map(|_| {
                let slot = self.local_count;
                self.local_count += 1;
                slot
            }).collect();
            bindings.push((names.iter().cloned().zip(slots.iter().copied()).collect::<Vec<_>>(), slots, *unpack));
        }
        for (names, _, _) in &bindings {
            self.locals.extend_from_slice(names);
        }
        let element = self.parse_expr()?;
        let value = if kind == CompKind::Set && matches!(self.token, Token::Colon) {
            self.advance()?;
            kind = CompKind::Dict;
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        self.locals.truncate(outer);
        let inner = self.restricted;
        let mut clauses = Vec::with_capacity(bindings.len());
        for (names, slots, unpack) in bindings {
            if !matches!(&self.token, Token::Ident(word) if word == "for") {
                return Err(CompileError::Syntax("expected 'for'".into()));
            }
            self.comprehension_target()?;
            self.advance()?;
            // Python's `for` source and conditions take no bare conditional.
            self.restricted = if clauses.is_empty() { enclosing } else { inner };
            let iter = self.parse_or()?;
            self.restricted = inner;
            self.locals.extend(names);
            let mut conditions = Vec::new();
            while matches!(self.token, Token::If) {
                self.advance()?;
                conditions.push(self.parse_or()?);
            }
            clauses.push(CompFor { slots, unpack, iter, conditions });
        }
        self.locals.truncate(outer);
        self.restricted = enclosing;
        self.expect(close, "the end of the comprehension")?;
        Ok(Ast::Comp { kind, element: Box::new(element), value, clauses })
    }

    fn parse_brace(&mut self) -> Result<Ast, CompileError> {
        self.advance()?;
        if matches!(self.token, Token::RBrace) {
            self.advance()?;
            return Ok(Ast::Dict(Vec::new()));
        }
        if let Some(targets) = self.comprehension_targets()? {
            return self.parse_comprehension(CompKind::Set, targets, Token::RBrace);
        }
        let first = self.parse_expr()?;
        let mut pairs = Vec::new();
        let mut items = Vec::new();
        if matches!(self.token, Token::Colon) {
            self.advance()?;
            pairs.push((first, self.parse_expr()?));
        } else {
            items.push(first);
        }
        while matches!(self.token, Token::Comma) {
            self.advance()?;
            if matches!(self.token, Token::RBrace) {
                break;
            }
            let key = self.parse_expr()?;
            if items.is_empty() {
                self.expect(Token::Colon, "':' in dictionary")?;
                pairs.push((key, self.parse_expr()?));
            } else {
                items.push(key);
            }
        }
        self.expect(Token::RBrace, "'}'")?;
        Ok(if items.is_empty() { Ast::Dict(pairs) } else { Ast::Set(items) })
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
        if matches!(&self.token, Token::Ident(word) if word == "lambda") {
            return self.descend(Self::parse_lambda);
        }
        self.descend(Self::parse_conditional)
    }

    fn parameter_name(&mut self) -> Result<String, CompileError> {
        let Token::Ident(name) = self.token.clone() else {
            return Err(CompileError::Syntax("expected a parameter name".into()));
        };
        self.advance()?;
        Ok(name)
    }

    fn parse_lambda(&mut self) -> Result<Ast, CompileError> {
        self.advance()?;
        let mut positional = Vec::new();
        let mut vararg = None;
        let mut keyword_only = Vec::new();
        let mut kwarg = None;
        let mut defaults = Vec::new();
        let mut positional_defaults = 0;
        let mut star = false;
        let invalid = || CompileError::Syntax("invalid lambda parameters".into());
        while !matches!(self.token, Token::Colon) {
            if kwarg.is_some() {
                return Err(invalid());
            }
            match self.token {
                Token::Star => {
                    if star {
                        return Err(invalid());
                    }
                    star = true;
                    self.advance()?;
                    if matches!(self.token, Token::Ident(_)) {
                        vararg = Some(self.parameter_name()?);
                    }
                }
                Token::StarStar => {
                    self.advance()?;
                    kwarg = Some(self.parameter_name()?);
                }
                _ => {
                    let name = self.parameter_name()?;
                    let default = if matches!(self.token, Token::Assign) {
                        self.advance()?;
                        // Defaults belong to the enclosing scope.
                        defaults.push(self.parse_expr()?);
                        true
                    } else {
                        false
                    };
                    if star {
                        keyword_only.push((name, default));
                    } else {
                        if !default && positional_defaults > 0 {
                            return Err(invalid());
                        }
                        positional_defaults += usize::from(default);
                        positional.push(name);
                    }
                }
            }
            if !matches!(self.token, Token::Comma) {
                break;
            }
            self.advance()?;
        }
        if star && vararg.is_none() && keyword_only.is_empty() {
            return Err(invalid());
        }
        self.expect(Token::Colon, "':' after lambda parameters")?;
        let start = self.local_count;
        let outer_locals = self.locals.len();
        let names = positional.iter()
            .chain(&vararg)
            .chain(keyword_only.iter().map(|(name, _)| name))
            .chain(&kwarg);
        for name in names {
            if self.locals[outer_locals..].iter().any(|(other, _)| other == name) {
                return Err(invalid());
            }
            self.locals.push((name.clone(), self.local_count));
            self.local_count += 1;
        }
        let restricted = std::mem::replace(&mut self.restricted, true);
        let function_start = std::mem::replace(&mut self.function_start, start);
        let outer_captures = std::mem::take(&mut self.captures);
        let body = self.parse_expr()?;
        let captures = std::mem::replace(&mut self.captures, outer_captures);
        self.restricted = restricted;
        self.function_start = function_start;
        self.locals.truncate(outer_locals);
        for &slot in &captures {
            self.capture(slot);
        }
        Ok(Ast::Lambda(Box::new(LambdaAst {
            positional,
            positional_defaults,
            vararg: vararg.is_some(),
            keyword_only,
            kwarg: kwarg.is_some(),
            defaults,
            slots: start..self.local_count,
            captures,
            body,
        })))
    }

    /// Note that the innermost `lambda` reads `slot` of an enclosing scope.
    fn capture(&mut self, slot: u16) {
        if slot < self.function_start && !self.captures.contains(&slot) {
            self.captures.push(slot);
        }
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
            Token::Ident(word) if word == "is" => {
                self.advance()?;
                if matches!(self.token, Token::Not) {
                    self.advance()?;
                    return Ok(Some(ChainCmp::IsNot));
                }
                return Ok(Some(ChainCmp::Is));
            }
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
                Token::LParen => {
                    if matches!(expr, Ast::Const(_) | Ast::Typed(..) | Ast::Text(_)) {
                        return Err(CompileError::Syntax("expression is not callable".into()));
                    }
                    let (args, _) = self.parse_call_args()?;
                    expr = call(expr, args);
                }
                Token::Dot => {
                    self.advance()?;
                    let Token::Ident(attr) = self.token.clone() else {
                        return Err(CompileError::Syntax("expected attribute name".into()));
                    };
                    self.advance()?;
                    if attr == "__next__" {
                        self.expect(Token::LParen, "'()' after __next__")?;
                        self.expect(Token::RParen, "')'")?;
                        expr = Ast::Intrinsic(Intrinsic::Next, vec![expr]);
                        continue;
                    }
                    if let Some(idx) = swizzle_index(&attr) {
                        expr = Ast::Attr(Box::new(expr), idx);
                    } else if let Some(&name) = NUMBER_ATTRIBUTES.iter()
                        .chain(&["is_integer", "format"])
                        .find(|&&name| name == attr)
                    {
                        expr = Ast::Attribute(Box::new(expr), name);
                    } else {
                        return Err(CompileError::RequiresPython(format!(
                            "unsupported attribute '.{attr}'"
                        )));
                    }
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
            Token::Str(_) | Token::FString(_) => self.parse_strings(),
            Token::Number(v) => {
                self.advance()?;
                Ok(Ast::Const(v))
            }
            Token::Integer(v) => {
                self.advance()?;
                Ok(Ast::Typed(v, NumKind::Int))
            }
            Token::LBrace => self.parse_brace(),
            Token::LParen => {
                self.advance()?;
                if matches!(self.token, Token::RParen) {
                    self.advance()?;
                    return Ok(Ast::Seq(Vec::new(), false));
                }
                if let Some(targets) = self.comprehension_targets()? {
                    return self.parse_comprehension(CompKind::Gen, targets, Token::RParen);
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
                if let Some(targets) = self.comprehension_targets()? {
                    return self.parse_comprehension(CompKind::List, targets, Token::RBracket);
                }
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
                if let Some(&(_, slot)) = self.locals.iter().rev().find(|(local, _)| local == &name) {
                    self.advance()?;
                    self.capture(slot);
                    return Ok(Ast::Local(slot));
                }
                match name.as_str() {
                    "None" => {
                        self.advance()?;
                        return Ok(Ast::NoneConst);
                    }
                    "True" | "False" => {
                        self.advance()?;
                        return Ok(Ast::Typed(f64::from(name == "True"), NumKind::Bool));
                    }
                    _ => {}
                }
                if let Some(index) = self.names.iter().rposition(|item| item == &name) {
                    if index == 0 || !self.restricted {
                        self.advance()?;
                        return Ok(if index == 0 {
                            Ast::Frame
                        } else {
                            Ast::Var((index - 1) as u32)
                        });
                    }
                    let global = builtin_name(&name).is_some()
                        || math_const(&name).is_some()
                        || matches!(name.as_str(), "self" | "noise")
                        || self.math_module && name == "math";
                    if !global {
                        self.advance()?;
                        return Ok(Ast::Undefined);
                    }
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
                    if !self.math_module {
                        self.advance()?;
                        return Ok(Ast::Undefined);
                    }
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
                    self.advance()?;
                    if let Some(c) = math_const(&member) {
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
                    self.advance()?;
                    let (args, _) = self.parse_call_args()?;
                    return make_noise_call(&member, args);
                }
                if let Some(c) = math_const(&name) {
                    self.advance()?;
                    return Ok(Ast::Const(c));
                }
                let builtin = builtin_name(&name);
                self.advance()?;
                // Unknown names in a function only fail if the body runs.
                if builtin.is_none() && self.restricted {
                    return Ok(Ast::Undefined);
                }
                if let Some(builtin) = builtin
                    && !matches!(self.token, Token::LParen)
                {
                    return Ok(Ast::Builtin(builtin));
                }
                let (args, trailing_comma) = self.parse_call_args()?;
                let Some(builtin) = builtin else {
                    return Err(CompileError::Syntax("unknown function or wrong argument count".into()));
                };
                // Function arguments and classes only exist as runtime values.
                let dynamic = matches!(builtin, "map" | "filter" | "type" | "isinstance" | "format")
                    || args.iter().any(|arg| match arg {
                        CallArg::Kw(key, _) => {
                            key == "key" || key == "default" && matches!(builtin, "min" | "max")
                        }
                        CallArg::Pos(_) => false,
                    });
                if dynamic {
                    return Ok(call(Ast::Builtin(builtin), args));
                }
                make_builtin(builtin, args, trailing_comma)
            }
            Token::Semi => Err(CompileError::RequiresPython(
                "multi-statement Python expressions are not supported".into(),
            )),
            _ => Err(CompileError::Syntax("expected expression".into())),
        }
    }

    /// Adjacent string literals and f-strings, which Python joins.
    fn parse_strings(&mut self) -> Result<Ast, CompileError> {
        let mut pieces = Vec::new();
        let mut formatted = false;
        loop {
            match self.token.clone() {
                Token::Str(text) => pieces.push(FAst::Literal(text)),
                Token::FString(parts) => {
                    formatted = true;
                    pieces.extend(self.parse_fparts(parts)?);
                }
                _ => break,
            }
            self.advance()?;
        }
        if formatted {
            return Ok(Ast::FString(pieces));
        }
        let text = pieces.into_iter().filter_map(|piece| match piece {
            FAst::Literal(text) => Some(text),
            FAst::Field { .. } => None,
        });
        Ok(Ast::Text(text.collect()))
    }

    fn parse_fparts(&mut self, parts: Vec<FPart>) -> Result<Vec<FAst>, CompileError> {
        parts.into_iter().map(|part| -> Result<FAst, CompileError> {
            Ok(match part {
                FPart::Text(text) => FAst::Literal(text),
                FPart::Field { start, end, conversion, spec } => FAst::Field {
                    value: Box::new(self.parse_field(start, end)?),
                    conversion,
                    spec: self.parse_fparts(spec)?,
                },
            })
        }).collect()
    }

    /// The expression of an f-string replacement field, in the current scope.
    fn parse_field(&mut self, start: usize, end: usize) -> Result<Ast, CompileError> {
        let bytes: &'a [u8] = self.lexer.bytes;
        let outer = std::mem::replace(&mut self.lexer, Lexer { bytes: &bytes[start..end], pos: 0 });
        let token = std::mem::replace(&mut self.token, Token::Eof);
        self.advance()?;
        let mut value = self.parse_expr()?;
        if matches!(self.token, Token::Comma) {
            let mut items = vec![value];
            while matches!(self.token, Token::Comma) {
                self.advance()?;
                if matches!(self.token, Token::Eof) {
                    break;
                }
                items.push(self.parse_expr()?);
            }
            value = Ast::Seq(items, false);
        }
        if !matches!(self.token, Token::Eof) {
            return Err(CompileError::Syntax("f-string: invalid expression".into()));
        }
        self.lexer = outer;
        self.token = token;
        Ok(value)
    }

    /// The arguments of a call, starting at its `(`.
    fn parse_call_args(&mut self) -> Result<(Vec<CallArg>, bool), CompileError> {
        if !matches!(self.token, Token::LParen) {
            return Err(CompileError::Syntax("expected function arguments".into()));
        }
        self.advance()?;
        let mut args = Vec::new();
        if matches!(self.token, Token::RParen) {
            self.advance()?;
            return Ok((args, false));
        }
        // A sole generator argument needs no parentheses of its own.
        if let Some(targets) = self.comprehension_targets()? {
            args.push(CallArg::Pos(self.parse_comprehension(CompKind::Gen, targets, Token::RParen)?));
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

/// Attributes of numbers that read as values.
const NUMBER_ATTRIBUTES: [&str; 4] = ["real", "imag", "numerator", "denominator"];

/// The functions and classes a driver expression can name.
const BUILTINS: &[&str] = &[
    "abs", "acos", "acosh", "all", "any", "asin", "asinh", "atan", "atan2", "atanh", "bool", "cbrt", "ceil",
    "chr", "clamp", "comb", "copysign", "cos", "cosh", "degrees", "dict", "dist", "divmod", "enumerate", "erf",
    "erfc", "exp", "exp2", "expm1", "fabs", "factorial", "filter", "float", "floor", "fma", "fmax", "fmin",
    "fmod", "format", "frexp", "fsum", "gamma", "gcd", "hypot", "int", "isclose", "isfinite", "isinf",
    "isinstance", "isnan", "isnormal", "isqrt", "issubnormal", "iter", "lcm", "ldexp", "len", "lerp", "lgamma",
    "list", "log", "log10", "log1p", "log2", "map", "max", "min", "modf", "next", "nextafter", "ord", "perm",
    "pow", "prod", "radians", "range", "remainder", "repr", "reversed", "round", "set", "signbit", "sin",
    "sinh", "smoothstep", "sorted", "sqrt", "str", "sum", "sumprod", "tan", "tanh", "trunc", "tuple", "type",
    "ulp", "zip",
];

fn builtin_name(name: &str) -> Option<&'static str> {
    BUILTINS.iter().find(|&&builtin| builtin == name).copied()
}

/// A call of `callee` whose arguments are bound at run time.
fn call(callee: Ast, args: Vec<CallArg>) -> Ast {
    let mut positional = Vec::new();
    let mut keywords = Vec::new();
    for arg in args {
        match arg {
            CallArg::Pos(value) => positional.push(value),
            CallArg::Kw(name, value) => keywords.push((name, value)),
        }
    }
    Ast::Call { callee: Box::new(callee), args: positional, keywords }
}

/// Keyword names, defaults and default types of the builtins that take them,
/// in positional order.
fn keyword_parameters(name: &str) -> &'static [(&'static str, f64, NumKind)] {
    use NumKind::{Bool, Float, Int};
    match name {
        "sorted" => &[("reverse", 0.0, Bool)],
        "enumerate" => &[("start", 0.0, Int)],
        "int" => &[("base", 10.0, Int)],
        "sum" => &[("start", 0.0, Int)],
        "prod" => &[("start", 1.0, Int)],
        "round" => &[("ndigits", 0.0, Int)],
        "nextafter" => &[("steps", 1.0, Int)],
        "isclose" => &[("rel_tol", 1e-9, Float), ("abs_tol", 0.0, Float)],
        _ => &[],
    }
}

/// Place keyword arguments after the positional ones, filling the gaps with
/// defaults.
fn order_arguments<T>(
    name: &str,
    positional: Vec<T>,
    keywords: Vec<(String, T)>,
    default_value: impl Fn(f64, NumKind) -> T,
) -> Result<Vec<T>, String> {
    let parameters = keyword_parameters(name);
    let required = if matches!(name, "nextafter" | "isclose") { 2 } else { 1 };
    let max_positional = match name {
        "prod" | "sorted" => 1,
        "isclose" => 2,
        _ => usize::MAX,
    };
    let mut args = positional;
    if args.len() > max_positional {
        return Err(format!("too many positional arguments to '{name}'"));
    }
    let mut named: [Option<T>; 2] = [None, None];
    for (key, value) in keywords {
        let Some(i) = parameters.iter().position(|(parameter, ..)| *parameter == key) else {
            return Err(format!("unexpected keyword '{key}' to '{name}'"));
        };
        if named[i].is_some() || args.len() < required || args.len() > required + i {
            return Err(format!("invalid keyword '{key}' to '{name}'"));
        }
        named[i] = Some(value);
    }
    if let Some(last) = named.iter().rposition(Option::is_some) {
        for (idx, (slot, &(_, value, kind))) in named.into_iter().zip(parameters).take(last + 1).enumerate() {
            if args.len() <= required + idx {
                args.push(slot.unwrap_or_else(|| default_value(value, kind)));
            }
        }
    }
    Ok(args)
}

/// The operation a builtin performs for a given argument count.
#[derive(Clone, Copy, Debug)]
enum Callee {
    Constant(f64, NumKind),
    Func1(Func1),
    Func2(Func2),
    Func3(Func3),
    Min,
    Max,
    Hypot,
    Intrinsic(Intrinsic),
}

fn select_builtin(name: &str, count: usize, trailing_comma: bool) -> Option<Callee> {
    let intrinsic = match (name, count) {
        ("min", 1) if trailing_comma => Some(Intrinsic::Min),
        ("max", 1) if trailing_comma => Some(Intrinsic::Max),
        ("min", 1..) => return Some(Callee::Min),
        ("max", 1..) => return Some(Callee::Max),
        ("hypot", _) => return Some(Callee::Hypot),
        ("bool", 0) => return Some(Callee::Constant(0.0, NumKind::Bool)),
        ("int", 0) => return Some(Callee::Constant(0.0, NumKind::Int)),
        ("float", 0) => return Some(Callee::Constant(0.0, NumKind::Float)),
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
        ("str", 0..=1) => Some(Intrinsic::Str),
        ("repr", 1) => Some(Intrinsic::Repr),
        ("ord", 1) => Some(Intrinsic::Ord),
        ("chr", 1) => Some(Intrinsic::Chr),
        ("divmod", 2) => Some(Intrinsic::Divmod),
        ("any", 1) => Some(Intrinsic::Any),
        ("all", 1) => Some(Intrinsic::All),
        ("sorted", 1..=2) => Some(Intrinsic::Sorted),
        ("reversed", 1) => Some(Intrinsic::Reversed),
        ("iter", 1) => Some(Intrinsic::Iter),
        ("next", 1..=2) => Some(Intrinsic::Next),
        ("list", 0..=1) => Some(Intrinsic::List),
        ("tuple", 0..=1) => Some(Intrinsic::Tuple),
        ("set", 0..=1) => Some(Intrinsic::Set),
        ("enumerate", 1..=2) => Some(Intrinsic::Enumerate),
        ("zip", _) => Some(Intrinsic::Zip),
        ("range", 1..=3) => Some(Intrinsic::Range),
        _ => None,
    };
    if let Some(fun) = intrinsic {
        return Some(Callee::Intrinsic(fun));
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
        return f.map(Callee::Func1);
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
        return f.map(Callee::Func2);
    } else if count == 3 {
        let f = match name {
            "lerp" => Some(Func3::Lerp),
            "clamp" => Some(Func3::Clamp),
            "smoothstep" => Some(Func3::Smoothstep),
            "fma" => Some(Func3::Fma),
            _ => None,
        };
        return f.map(Callee::Func3);
    }
    None
}

fn make_builtin(name: &str, raw_args: Vec<CallArg>, trailing_comma: bool) -> Result<Ast, CompileError> {
    let mut positional = Vec::with_capacity(raw_args.len());
    let mut keywords = Vec::new();
    for arg in raw_args {
        match arg {
            CallArg::Pos(value) => positional.push(value),
            CallArg::Kw(name, value) => keywords.push((name, value)),
        }
    }
    if name == "dict" {
        if !positional.is_empty() {
            return Err(CompileError::RequiresPython("dict() takes keywords only".into()));
        }
        return Ok(Ast::Dict(keywords.into_iter().map(|(key, value)| (Ast::Text(key), value)).collect()));
    }
    let args = order_arguments(name, positional, keywords, |value, kind| constant((value, kind)))
        .map_err(CompileError::Syntax)?;
    let Some(callee) = select_builtin(name, args.len(), trailing_comma) else {
        return Err(CompileError::Syntax("unknown function or wrong argument count".into()));
    };
    let mut rest = args.into_iter();
    let mut next = || rest.next().map(Box::new).ok_or_else(|| CompileError::Syntax("missing argument".into()));
    Ok(match callee {
        Callee::Constant(value, kind) => constant((value, kind)),
        Callee::Func1(f) => Ast::Func1(f, next()?),
        Callee::Func2(f) => Ast::Func2(f, next()?, next()?),
        Callee::Func3(f) => Ast::Func3(f, next()?, next()?, next()?),
        Callee::Min => Ast::Min(rest.collect()),
        Callee::Max => Ast::Max(rest.collect()),
        Callee::Hypot => Ast::Hypot(rest.collect()),
        Callee::Intrinsic(fun) => Ast::Intrinsic(fun, rest.collect()),
    })
}
