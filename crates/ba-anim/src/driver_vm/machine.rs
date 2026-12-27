//! The value-stack interpreter, function calls and the builtins that are
//! reached through a value.

use super::{
    BinOp, Callee, CmpOp, CompKind, CompiledExpr, EvalError, Func1, MAX_VALUE_LEN, NUMBER_ATTRIBUTES, NumKind,
    Op, SelfInputs, TypeTag, Val, apply_func1, apply_func2, apply_func3, exact_integer, extremum, finish1, format,
    insert_pair, iterable_extremum, order_arguments, pop_num, pop_vec3, select_builtin, slice_indices,
    typed_bin, unique,
};
use crate::driver_noise;
use std::sync::{Arc, Mutex, PoisonError};

/// Comprehension steps and function calls one evaluation may take.
const MAX_ITERATIONS: usize = 1 << 16;
/// Nested function calls, which recurse on the native stack.
const MAX_CALL_DEPTH: usize = 64;

/// A variable bound inside the expression. Closures share it, so they see
/// later rebinding, as Python cells do.
type Cell = Arc<Mutex<Val>>;

fn cell(value: Val) -> Cell {
    Arc::new(Mutex::new(value))
}

fn read(cell: &Cell) -> Val {
    cell.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn write(cell: &Cell, value: Val) {
    *cell.lock().unwrap_or_else(PoisonError::into_inner) = value;
}

/// A compiled `lambda`. Its slots are the parameters in declaration order
/// (positional, `*`, keyword-only, `**`) followed by the variables of the
/// comprehensions in its body.
#[derive(Clone, Debug)]
pub(super) struct Function {
    pub entry: u32,
    pub positional: Vec<Arc<str>>,
    pub positional_defaults: usize,
    pub vararg: bool,
    /// Name and whether it has a default.
    pub keyword_only: Vec<(Arc<str>, bool)>,
    pub kwarg: bool,
    pub slots: std::ops::Range<u16>,
    /// Slots of enclosing scopes the body reads.
    pub captures: Vec<u16>,
}

impl Function {
    pub(super) fn default_count(&self) -> usize {
        self.positional_defaults + self.keyword_only.iter().filter(|(_, default)| *default).count()
    }

    /// Python's argument binding, in slot order.
    fn bind(
        &self,
        defaults: &[Val],
        mut args: Vec<Val>,
        keywords: Vec<(Arc<str>, Val)>,
    ) -> Result<Vec<Val>, EvalError> {
        let positional = self.positional.len();
        let rest = args.split_off(args.len().min(positional));
        if !rest.is_empty() && !self.vararg {
            return Err(EvalError::Type);
        }
        let mut named: Vec<Option<Val>> = args.into_iter().map(Some).collect();
        named.resize_with(positional, || None);
        let mut keyword_only: Vec<Option<Val>> = vec![None; self.keyword_only.len()];
        let mut extra = Vec::new();
        for (name, value) in keywords {
            let slot = if let Some(i) = self.positional.iter().position(|n| *n == name) {
                &mut named[i]
            } else if let Some(i) = self.keyword_only.iter().position(|(n, _)| *n == name) {
                &mut keyword_only[i]
            } else {
                if !self.kwarg {
                    return Err(EvalError::Type);
                }
                extra.push((Val::Text(name), value));
                continue;
            };
            if slot.replace(value).is_some() {
                return Err(EvalError::Type);
            }
        }
        let mut bound = Vec::with_capacity(positional + keyword_only.len() + 2);
        let first_default = positional - self.positional_defaults;
        for (i, value) in named.into_iter().enumerate() {
            bound.push(match value {
                Some(value) => value,
                None if i >= first_default => defaults[i - first_default].clone(),
                None => return Err(EvalError::Type),
            });
        }
        if self.vararg {
            bound.push(Val::Seq(rest, false));
        }
        let mut next_default = self.positional_defaults;
        for (value, (_, has_default)) in keyword_only.into_iter().zip(&self.keyword_only) {
            let default = has_default.then(|| {
                next_default += 1;
                &defaults[next_default - 1]
            });
            bound.push(value.or_else(|| default.cloned()).ok_or(EvalError::Type)?);
        }
        if self.kwarg {
            bound.push(Val::Dict(extra));
        }
        Ok(bound)
    }
}

/// A function value made by evaluating a `lambda`.
#[derive(Debug)]
pub(crate) struct Closure {
    function: u16,
    defaults: Vec<Val>,
    /// Cells for `Function::captures`.
    captured: Vec<Cell>,
}

/// Arguments of one call instruction.
#[derive(Clone, Debug)]
pub(super) struct CallSite {
    pub positional: u16,
    pub keywords: Vec<Arc<str>>,
}

struct Machine<'a> {
    expr: &'a CompiledExpr,
    frame: f64,
    vars: &'a [f64],
    kinds: &'a [NumKind],
    self_vals: SelfInputs<'a>,
    locals: Vec<Cell>,
    iterations: usize,
    calls: usize,
}

pub(super) fn evaluate<'a>(
    expr: &'a CompiledExpr,
    frame: f64,
    vars: &'a [f64],
    kinds: &'a [NumKind],
    self_vals: SelfInputs<'a>,
) -> Result<f64, EvalError> {
    let locals = (0..expr.local_count).map(|_| cell(Val::None)).collect();
    let mut machine = Machine { expr, frame, vars, kinds, self_vals, locals, iterations: 0, calls: 0 };
    machine.run(0)?.as_num()
}

fn pop(stack: &mut Vec<Val>) -> Result<Val, EvalError> {
    stack.pop().ok_or(EvalError::Limit)
}

fn split(stack: &mut Vec<Val>, count: usize) -> Result<Vec<Val>, EvalError> {
    let base = stack.len().checked_sub(count).ok_or(EvalError::Limit)?;
    Ok(stack.split_off(base))
}

/// `type(value)`.
fn type_of(value: &Val) -> Result<TypeTag, EvalError> {
    Ok(match value {
        Val::Num(_, NumKind::Float) => TypeTag::Float,
        Val::Num(_, NumKind::Int) => TypeTag::Int,
        Val::Num(_, NumKind::Bool) => TypeTag::Bool,
        Val::Text(_) => TypeTag::Str,
        Val::Seq(_, true) => TypeTag::List,
        Val::Seq(_, false) => TypeTag::Tuple,
        Val::None => TypeTag::NoneType,
        Val::Set(_) => TypeTag::Set,
        Val::Dict(_) => TypeTag::Dict,
        Val::Type(_) => TypeTag::Type,
        Val::Func(_) => TypeTag::Function,
        Val::Builtin(_) | Val::Method(..) => TypeTag::BuiltinFunction,
        Val::Iter(_) => return Err(EvalError::Type),
    })
}

fn is_instance(value: &Val, classes: &Val) -> Result<bool, EvalError> {
    match classes {
        Val::Type(class) => {
            let tag = type_of(value)?;
            Ok(tag == *class || tag == TypeTag::Bool && *class == TypeTag::Int)
        }
        Val::Seq(classes, false) => {
            for class in classes {
                if is_instance(value, class)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Err(EvalError::Type),
    }
}

impl Machine<'_> {
    fn tick(&mut self) -> Result<(), EvalError> {
        self.iterations += 1;
        if self.iterations > MAX_ITERATIONS { Err(EvalError::Limit) } else { Ok(()) }
    }

    fn call(&mut self, callee: Val, args: Vec<Val>, keywords: Vec<(Arc<str>, Val)>) -> Result<Val, EvalError> {
        self.tick()?;
        match callee {
            Val::Func(closure) => self.call_closure(&closure, args, keywords),
            Val::Builtin(name) => self.call_builtin(name, args, keywords),
            Val::Type(TypeTag::NoneType) if args.is_empty() && keywords.is_empty() => Ok(Val::None),
            Val::Type(TypeTag::NoneType | TypeTag::Function | TypeTag::BuiltinFunction) => Err(EvalError::Type),
            Val::Type(tag) => self.call_builtin(tag.name(), args, keywords),
            Val::Method(target, "format") => {
                let Val::Text(template) = &*target else { return Err(EvalError::Type) };
                Ok(Val::Text(format::str_format(template, &args, &keywords)?.into()))
            }
            Val::Method(target, "is_integer") if args.is_empty() && keywords.is_empty() => {
                Ok(Val::bool(target.as_num()?.fract() == 0.0))
            }
            _ => Err(EvalError::Type),
        }
    }

    fn call_closure(
        &mut self,
        closure: &Closure,
        args: Vec<Val>,
        keywords: Vec<(Arc<str>, Val)>,
    ) -> Result<Val, EvalError> {
        if self.calls >= MAX_CALL_DEPTH {
            return Err(EvalError::Limit);
        }
        let expr = self.expr;
        let function = expr.functions.get(usize::from(closure.function)).ok_or(EvalError::Type)?;
        let bound = function.bind(&closure.defaults, args, keywords)?;
        let start = usize::from(function.slots.start);
        let saved: Vec<Cell> = function.slots.clone()
            .map(|slot| std::mem::replace(&mut self.locals[usize::from(slot)], cell(Val::None)))
            .collect();
        for (i, value) in bound.into_iter().enumerate() {
            write(&self.locals[start + i], value);
        }
        let outer: Vec<Cell> = function.captures.iter().zip(&closure.captured)
            .map(|(&slot, cell)| std::mem::replace(&mut self.locals[usize::from(slot)], cell.clone()))
            .collect();
        self.calls += 1;
        let result = self.run(function.entry as usize);
        self.calls -= 1;
        for (&slot, cell) in function.captures.iter().zip(outer) {
            self.locals[usize::from(slot)] = cell;
        }
        for (slot, cell) in function.slots.clone().zip(saved) {
            self.locals[usize::from(slot)] = cell;
        }
        result
    }

    fn call_builtin(
        &mut self,
        name: &'static str,
        mut args: Vec<Val>,
        mut keywords: Vec<(Arc<str>, Val)>,
    ) -> Result<Val, EvalError> {
        match name {
            "min" | "max" => self.extreme(if name == "max" { CmpOp::Gt } else { CmpOp::Lt }, args, keywords),
            "sorted" => {
                let mut key = Val::None;
                let mut reverse = false;
                for (name, value) in keywords {
                    match &*name {
                        "key" => key = value,
                        "reverse" => reverse = value.is_truthy(),
                        _ => return Err(EvalError::Type),
                    }
                }
                let (Some(iterable), true) = (args.pop(), args.is_empty()) else { return Err(EvalError::Type) };
                let items = iterable.into_elements()?;
                let keys = self.keys(&key, &items)?;
                let order = super::intrinsics::sorted(keys.as_deref().unwrap_or(&items), reverse)?;
                Ok(Val::Seq(order.into_iter().map(|i| items[i].clone()).collect(), true))
            }
            "map" => {
                if args.len() < 2 || !keywords.is_empty() {
                    return Err(EvalError::Type);
                }
                let columns = args.split_off(1).into_iter().map(Val::into_elements)
                    .collect::<Result<Vec<_>, _>>()?;
                let function = args.pop().ok_or(EvalError::Type)?;
                let len = columns.iter().map(Vec::len).min().unwrap_or(0);
                let mut out = Vec::with_capacity(len);
                for i in 0..len {
                    let row = columns.iter().map(|column| column[i].clone()).collect();
                    out.push(self.call(function.clone(), row, Vec::new())?);
                }
                Ok(Val::Iter(out.into_iter()))
            }
            "filter" => {
                let (Ok([function, iterable]), true) = (<[Val; 2]>::try_from(args), keywords.is_empty()) else {
                    return Err(EvalError::Type);
                };
                let mut out = Vec::new();
                for item in iterable.into_elements()? {
                    let keep = match &function {
                        Val::None => item.is_truthy(),
                        _ => self.call(function.clone(), vec![item.clone()], Vec::new())?.is_truthy(),
                    };
                    if keep {
                        out.push(item);
                    }
                }
                Ok(Val::Iter(out.into_iter()))
            }
            "type" => match args.as_slice() {
                [value] if keywords.is_empty() => Ok(Val::Type(type_of(value)?)),
                _ => Err(EvalError::Type),
            },
            "isinstance" => match args.as_slice() {
                [value, classes] if keywords.is_empty() => Ok(Val::bool(is_instance(value, classes)?)),
                _ => Err(EvalError::Type),
            },
            "format" => {
                let spec: &str = match args.as_slice() {
                    [_] => "",
                    [_, Val::Text(spec)] => spec,
                    _ => return Err(EvalError::Type),
                };
                if !keywords.is_empty() {
                    return Err(EvalError::Type);
                }
                Ok(Val::Text(format::format(&args[0], spec)?.into()))
            }
            "dict" if args.is_empty() => {
                let mut pairs = Vec::with_capacity(keywords.len());
                for (name, value) in keywords.drain(..) {
                    insert_pair(&mut pairs, Val::Text(name), value);
                }
                Ok(Val::Dict(pairs))
            }
            _ => {
                let keywords = keywords.into_iter().map(|(name, value)| (name.to_string(), value)).collect();
                let args = order_arguments(name, args, keywords, Val::Num).map_err(|_| EvalError::Type)?;
                apply(select_builtin(name, args.len(), false).ok_or(EvalError::Type)?, &args)
            }
        }
    }

    /// The `key=` results, or `None` when the values are their own keys.
    fn keys(&mut self, key: &Val, items: &[Val]) -> Result<Option<Vec<Val>>, EvalError> {
        if matches!(key, Val::None) {
            return Ok(None);
        }
        items.iter()
            .map(|item| self.call(key.clone(), vec![item.clone()], Vec::new()))
            .collect::<Result<_, _>>()
            .map(Some)
    }

    /// `min` and `max` with `key=` or `default=`.
    fn extreme(&mut self, cmp: CmpOp, mut args: Vec<Val>, keywords: Vec<(Arc<str>, Val)>) -> Result<Val, EvalError> {
        let mut key = Val::None;
        let mut default = None;
        for (name, value) in keywords {
            match &*name {
                "key" => key = value,
                "default" => default = Some(value),
                _ => return Err(EvalError::Type),
            }
        }
        let mut items = match args.len() {
            0 => return Err(EvalError::Type),
            1 => args.pop().ok_or(EvalError::Type)?.into_elements()?,
            _ if default.is_some() => return Err(EvalError::Type),
            _ => args,
        };
        if items.is_empty() {
            return default.ok_or(EvalError::Math);
        }
        let keys = self.keys(&key, &items)?;
        let ranked = keys.as_deref().unwrap_or(&items);
        let mut best = 0;
        for i in 1..ranked.len() {
            if ranked[i].compare(cmp, &ranked[best])? {
                best = i;
            }
        }
        Ok(items.swap_remove(best))
    }

    /// Execute from `pc` until the end of the program or a function's return.
    fn run(&mut self, mut pc: usize) -> Result<Val, EvalError> {
        let expr = self.expr;
        let mut stack: Vec<Val> = Vec::with_capacity(expr.max_stack);
        let ops = expr.ops.as_slice();
        let consts = expr.consts.as_slice();
        let mut builders: Vec<Vec<Val>> = Vec::new();
        while pc < ops.len() {
            let op = ops[pc];
            pc += 1;
            match op {
                Op::Return => return pop(&mut stack),
                Op::Builtin(name) => stack.push(match TypeTag::from_name(name) {
                    Some(tag) => Val::Type(tag),
                    None => Val::Builtin(name),
                }),
                Op::MakeFunc(index) => {
                    let function = expr.functions.get(usize::from(index)).ok_or(EvalError::Type)?;
                    let defaults = split(&mut stack, function.default_count())?;
                    let captured = function.captures.iter()
                        .map(|&slot| self.locals[usize::from(slot)].clone())
                        .collect();
                    stack.push(Val::Func(Arc::new(Closure { function: index, defaults, captured })));
                }
                Op::Call(index) => {
                    let site = expr.sites.get(usize::from(index)).ok_or(EvalError::Type)?;
                    let values = split(&mut stack, site.keywords.len())?;
                    let keywords = site.keywords.iter().cloned().zip(values).collect();
                    let args = split(&mut stack, usize::from(site.positional))?;
                    let callee = pop(&mut stack)?;
                    stack.push(self.call(callee, args, keywords)?);
                }
                Op::GetAttr(name) => {
                    let target = pop(&mut stack)?;
                    let method = matches!(
                        (name, &target),
                        ("format", Val::Text(_)) | ("is_integer", Val::Num(..))
                    );
                    stack.push(if method {
                        Val::Method(Arc::new(target), name)
                    } else if NUMBER_ATTRIBUTES.contains(&name) {
                        format::number_attribute(&target, name)?
                    } else {
                        return Err(EvalError::Type);
                    });
                }
                Op::Undefined => return Err(EvalError::Type),
                Op::FormatValue(conversion) => {
                    let Val::Text(spec) = pop(&mut stack)? else { return Err(EvalError::Type) };
                    let value = format::converted(pop(&mut stack)?, conversion)?;
                    stack.push(Val::Text(format::format(&value, &spec)?.into()));
                }
                Op::Concat(n) => {
                    let mut text = String::new();
                    for part in split(&mut stack, usize::from(n))? {
                        let Val::Text(part) = part else { return Err(EvalError::Type) };
                        if text.len() + part.len() > MAX_VALUE_LEN {
                            return Err(EvalError::Limit);
                        }
                        text.push_str(&part);
                    }
                    stack.push(Val::Text(text.into()));
                }
                Op::FreshLocal(slot) => self.locals[usize::from(slot)] = cell(Val::None),
                Op::NoneConst => stack.push(Val::None),
                Op::Is(negated) => {
                    let b = pop(&mut stack)?;
                    let a = pop(&mut stack)?;
                    stack.push(Val::bool(a.is_same(&b) != negated));
                }
                Op::BuildSet(n) => {
                    let set = unique(split(&mut stack, usize::from(n))?);
                    stack.push(Val::Set(set));
                }
                Op::BuildDict(n) => {
                    let mut items = split(&mut stack, 2 * usize::from(n))?.into_iter();
                    let mut pairs = Vec::with_capacity(usize::from(n));
                    while let (Some(key), Some(value)) = (items.next(), items.next()) {
                        insert_pair(&mut pairs, key, value);
                    }
                    stack.push(Val::Dict(pairs));
                }
                Op::CompBegin => builders.push(Vec::new()),
                Op::CompAdd => {
                    let value = pop(&mut stack)?;
                    let builder = builders.last_mut().ok_or(EvalError::Limit)?;
                    if builder.len() >= MAX_VALUE_LEN {
                        return Err(EvalError::Limit);
                    }
                    builder.push(value);
                }
                Op::CompAddPair => {
                    let value = pop(&mut stack)?;
                    let key = pop(&mut stack)?;
                    let builder = builders.last_mut().ok_or(EvalError::Limit)?;
                    if builder.len() >= MAX_VALUE_LEN {
                        return Err(EvalError::Limit);
                    }
                    builder.push(Val::Seq(vec![key, value], false));
                }
                Op::CompEnd(kind) => {
                    let items = builders.pop().ok_or(EvalError::Limit)?;
                    stack.push(match kind {
                        CompKind::List => Val::Seq(items, true),
                        CompKind::Gen => Val::Iter(items.into_iter()),
                        CompKind::Set => Val::Set(unique(items)),
                        CompKind::Dict => {
                            let mut pairs = Vec::with_capacity(items.len());
                            for item in items {
                                let Val::Seq(pair, _) = item else { return Err(EvalError::Type) };
                                let mut pair = pair.into_iter();
                                let (Some(key), Some(value)) = (pair.next(), pair.next()) else {
                                    return Err(EvalError::Type);
                                };
                                insert_pair(&mut pairs, key, value);
                            }
                            Val::Dict(pairs)
                        }
                    });
                }
                Op::GetIter => {
                    let value = pop(&mut stack)?;
                    stack.push(Val::Iter(value.into_elements()?.into_iter()));
                }
                Op::ForIter(exit) => {
                    self.tick()?;
                    let Some(Val::Iter(iter)) = stack.last_mut() else { return Err(EvalError::Limit) };
                    match iter.next() {
                        Some(item) => stack.push(item),
                        None => {
                            stack.pop();
                            pc = exit as usize;
                        }
                    }
                }
                Op::Unpack(n) => {
                    let items = pop(&mut stack)?.into_elements()?;
                    if items.len() != usize::from(n) {
                        return Err(EvalError::Math);
                    }
                    stack.extend(items.into_iter().rev());
                }
                Op::StoreLocal(slot) => write(&self.locals[usize::from(slot)], pop(&mut stack)?),
                Op::LoadLocal(slot) => stack.push(read(&self.locals[usize::from(slot)])),
                Op::Const(i) => stack.push(Val::float(consts[i as usize])),
                Op::ConstInt(i) => stack.push(Val::int(consts[i as usize])),
                Op::ConstBool(value) => stack.push(Val::bool(value)),
                Op::Text(i) => stack.push(Val::Text(expr.texts[i as usize].clone())),
                Op::ConstZero => stack.push(Val::float(0.0)),
                Op::ConstOne => stack.push(Val::float(1.0)),
                Op::LoadFrame => stack.push(Val::float(self.frame)),
                Op::LoadVar(i) => {
                    let i = i as usize;
                    let kind = self.kinds.get(i).copied().unwrap_or(NumKind::Float);
                    stack.push(Val::Num(self.vars.get(i).copied().unwrap_or(0.0), kind));
                }
                Op::LoadSelf(i) => stack.push(self.self_vals.value(i as usize)),
                Op::Tuck => {
                    let b = pop(&mut stack)?;
                    let a = pop(&mut stack)?;
                    stack.push(b.clone());
                    stack.push(a);
                    stack.push(b);
                }
                Op::Pop => {
                    pop(&mut stack)?;
                }
                Op::Neg => {
                    let (v, kind) = pop(&mut stack)?.number()?;
                    let kind = if kind == NumKind::Float { kind } else { NumKind::Int };
                    stack.push(Val::Num(finish1(-v, v)?, kind));
                }
                Op::BitNot => {
                    let (v, kind) = pop(&mut stack)?.number()?;
                    if kind == NumKind::Float {
                        return Err(EvalError::Type);
                    }
                    if !v.is_finite() {
                        return Err(EvalError::Math);
                    }
                    stack.push(Val::int((!(v.trunc() as i64)) as f64));
                }
                Op::Not => {
                    let v = pop(&mut stack)?;
                    stack.push(Val::bool(!v.is_truthy()));
                }
                Op::Bin(bop) => {
                    let b = pop(&mut stack)?;
                    let a = pop(&mut stack)?;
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
                        (BinOp::Mod, Val::Text(template), args) => {
                            stack.push(Val::Text(format::printf(&template, &args)?.into()));
                        }
                        (_, Val::Num(x, xk), Val::Num(y, yk)) => {
                            let (value, kind) = typed_bin(bop, (x, xk), (y, yk))?;
                            stack.push(Val::Num(value, kind));
                        }
                        _ => return Err(EvalError::Type),
                    }
                }
                Op::Cmp(cop) => {
                    let b = pop(&mut stack)?;
                    let a = pop(&mut stack)?;
                    stack.push(Val::bool(a.compare(cop, &b)?));
                }
                Op::Jump(target) => pc = target as usize,
                Op::JumpIfFalsePop(target) => {
                    if !pop(&mut stack)?.is_truthy() {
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
                Op::Func1(Func1::Bool) => {
                    let v = pop(&mut stack)?;
                    stack.push(Val::bool(v.is_truthy()));
                }
                Op::Func1(f) => {
                    let a = pop(&mut stack)?;
                    stack.push(apply_func1(f, &a)?);
                }
                Op::Func2(f) => {
                    let b = pop(&mut stack)?;
                    let a = pop(&mut stack)?;
                    stack.push(apply_func2(f, &a, &b)?);
                }
                Op::Func3(f) => {
                    let c = pop(&mut stack)?;
                    let b = pop(&mut stack)?;
                    let a = pop(&mut stack)?;
                    stack.push(apply_func3(f, &a, &b, &c)?);
                }
                Op::Min(n) | Op::Max(n) => {
                    let cmp = if matches!(op, Op::Max(_)) { CmpOp::Gt } else { CmpOp::Lt };
                    let args = split(&mut stack, usize::from(n))?;
                    stack.push(match args.as_slice() {
                        [value] if !matches!(value, Val::Num(..)) => iterable_extremum(value, cmp)?,
                        args => extremum(args, cmp)?.clone(),
                    });
                }
                Op::Hypot(n) => {
                    let args = split(&mut stack, usize::from(n))?;
                    stack.push(apply(Callee::Hypot, &args)?);
                }
                Op::BuildSeq(n, list) => {
                    let items = split(&mut stack, usize::from(n))?;
                    stack.push(Val::Seq(items, list));
                }
                Op::Index => {
                    let key = pop(&mut stack)?;
                    let target = pop(&mut stack)?;
                    if let Val::Dict(pairs) = target {
                        let value = pairs.into_iter().find(|(k, _)| k.equal(&key)).ok_or(EvalError::Index)?.1;
                        stack.push(value);
                        continue;
                    }
                    let index = exact_integer(key.as_num()?).map_err(|_| EvalError::Index)?;
                    let len = target.len()? as i64;
                    let index = if index < 0 { index + len } else { index };
                    if !(0..len).contains(&index) {
                        return Err(EvalError::Index);
                    }
                    let index = index as usize;
                    stack.push(match target {
                        Val::Seq(mut items, _) => items.swap_remove(index),
                        Val::Text(text) => {
                            let c = text.chars().nth(index).ok_or(EvalError::Index)?;
                            Val::Text(c.to_string().into())
                        }
                        _ => return Err(EvalError::Type),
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
                    let target = pop(&mut stack)?;
                    let len = target.len()? as i64;
                    let indices = slice_indices(len, start, stop, step)?;
                    stack.push(match target {
                        Val::Seq(items, list) => Val::Seq(indices.map(|i| items[i].clone()).collect(), list),
                        Val::Text(text) => {
                            let chars: Vec<_> = text.chars().collect();
                            Val::Text(indices.map(|i| chars[i]).collect::<String>().into())
                        }
                        _ => return Err(EvalError::Type),
                    });
                }
                Op::Attr(idx) => {
                    let Val::Seq(mut seq, _) = pop(&mut stack)? else { return Err(EvalError::Type) };
                    if usize::from(idx) >= seq.len() {
                        return Err(EvalError::Index);
                    }
                    stack.push(seq.swap_remove(idx.into()));
                }
                Op::In(negated) => {
                    let haystack = pop(&mut stack)?;
                    let needle = pop(&mut stack)?;
                    let found = match (haystack, needle) {
                        (Val::Seq(items, _) | Val::Set(items), needle) => items.iter().any(|v| v.equal(&needle)),
                        (Val::Iter(items), needle) => items.as_slice().iter().any(|v| v.equal(&needle)),
                        (Val::Dict(pairs), needle) => pairs.iter().any(|(key, _)| key.equal(&needle)),
                        (Val::Text(text), Val::Text(needle)) => text.contains(needle.as_ref()),
                        _ => return Err(EvalError::Type),
                    };
                    stack.push(Val::bool(found != negated));
                }
                Op::Intrinsic(fun, n) => {
                    let args = split(&mut stack, usize::from(n))?;
                    stack.push(fun.eval(&args)?);
                }
                Op::NoiseRandom => stack.push(Val::float(driver_noise::random())),
                Op::Noise1(basis) => {
                    let v = pop_vec3(&mut stack)?;
                    stack.push(Val::float(driver_noise::noise(v, basis)));
                }
                Op::NoiseTurb(basis) => {
                    let freq = pop_num(&mut stack)? as f32;
                    let amp = pop_num(&mut stack)? as f32;
                    let hard = pop_num(&mut stack)? != 0.0;
                    let oct = pop_num(&mut stack)?.trunc() as i32;
                    let v = pop_vec3(&mut stack)?;
                    stack.push(Val::float(driver_noise::turbulence(v, oct, hard, basis, amp, freq)));
                }
                Op::NoiseFractal(basis) => {
                    let oct = pop_num(&mut stack)? as f32;
                    let lac = pop_num(&mut stack)? as f32;
                    let h = pop_num(&mut stack)? as f32;
                    let v = pop_vec3(&mut stack)?;
                    stack.push(Val::float(driver_noise::fractal(v, h, lac, oct, basis)));
                }
            }
        }
        if stack.len() == 1 { pop(&mut stack) } else { Err(EvalError::Limit) }
    }
}

/// Apply a resolved builtin to its evaluated arguments.
fn apply(callee: Callee, args: &[Val]) -> Result<Val, EvalError> {
    let arg = |i: usize| args.get(i).ok_or(EvalError::Type);
    match callee {
        Callee::Constant(value, kind) => Ok(Val::Num(value, kind)),
        Callee::Func1(f) => apply_func1(f, arg(0)?),
        Callee::Func2(f) => apply_func2(f, arg(0)?, arg(1)?),
        Callee::Func3(f) => apply_func3(f, arg(0)?, arg(1)?, arg(2)?),
        Callee::Min => Ok(extremum(args, CmpOp::Lt)?.clone()),
        Callee::Max => Ok(extremum(args, CmpOp::Gt)?.clone()),
        Callee::Hypot => args.iter()
            .try_fold(0.0_f64, |acc, value| Ok(acc.hypot(value.as_num()?)))
            .map(Val::float),
        Callee::Intrinsic(fun) => fun.eval(args),
    }
}
