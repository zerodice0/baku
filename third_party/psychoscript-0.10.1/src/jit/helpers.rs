//! What compiled code calls. A helper either does all its instruction does and answers, or answers `RETRY` with nothing
//! done, and the interpreter runs the instruction: so an error is always raised there, where its place is known.
#![allow(unsafe_code)]

use super::unit::{Cell, RETRY, STEP_DONE, Site};
use crate::bytecode::Arith;
use crate::object::{Atom, FROZEN, IterKind, Kind, Obj, SPARSE};
use crate::value::{Id, Slot, Value};
use crate::vm::Vm;

/// Fuel an allocating or growing built-in spends, as `call_fast_native` does.
const NATIVE_FUEL: i32 = 50;

/// Room for one more object without raising the object limit, which must be raised by the interpreter at its own place.
#[inline(always)]
fn room(vm: &Vm) -> bool {
    vm.heap.len() < vm.gc.obj_limit
        || (vm.fatal.is_none()
            && (vm.heap.len() < vm.gc.max_objects as usize || vm.gc.free_len() != 0))
}

#[inline(always)]
fn spend(vm: &mut Vm, n: i32) -> bool {
    if vm.budget <= n + 1 {
        return false;
    }
    vm.budget -= n;
    vm.host.meter.fuel += n;
    true
}

#[inline(always)]
fn obj_bits(id: Id) -> u64 {
    Slot::pack(Value::Obj(id)).0
}

/// Records an exit; the innermost frame's comes first.
pub(super) unsafe extern "C" fn record(vm: *mut Vm, exit: u32, base: *mut Slot) {
    unsafe { (*vm).jit.records.push((exit, base)) }
}

/// The code of a cell nothing was compiled for yet.
pub(super) unsafe extern "C" fn stub(
    vm: *mut Vm,
    base: *mut Slot,
    depth: i64,
    cell: *mut Cell,
) -> u64 {
    unsafe {
        if !(*vm).jit_compile_call(cell, base) {
            return RETRY;
        }
        ((*cell).code)(vm, base, depth, cell)
    }
}

/// Calls a one-argument `Math` built-in on a number.
pub(super) unsafe extern "C" fn math1(vm: *mut Vm, f: usize, x: f64) -> f64 {
    unsafe { native(vm, f, &[Value::Num(x)]) }
}

pub(super) unsafe extern "C" fn math2(vm: *mut Vm, f: usize, x: f64, y: f64) -> f64 {
    unsafe { native(vm, f, &[Value::Num(x), Value::Num(y)]) }
}

pub(super) unsafe extern "C" fn math3(vm: *mut Vm, f: usize, x: f64, y: f64, z: f64) -> f64 {
    unsafe { native(vm, f, &[Value::Num(x), Value::Num(y), Value::Num(z)]) }
}

/// The methods of `Math` this is used for only compute on numbers they are given.
unsafe fn native(vm: *mut Vm, f: usize, args: &[Value]) -> f64 {
    let f: crate::vm::NativeFn = unsafe { std::mem::transmute(f) };
    match f(unsafe { &mut *vm }, Value::Undef, args, 0) {
        Ok(Value::Num(x)) => x,
        _ => f64::NAN,
    }
}

pub(super) extern "C" fn rem(x: f64, y: f64) -> f64 {
    crate::vm::js_rem(x, y)
}

pub(super) extern "C" fn pow(x: f64, y: f64) -> f64 {
    crate::vm::js_pow(x, y)
}

pub(super) extern "C" fn to_int32(x: f64) -> i32 {
    crate::value::to_int32(x)
}

/// The `Math` functions of one number that are called as they are.
pub(super) fn pure1(name: &str) -> Option<usize> {
    macro_rules! table {
        ($($n:literal $f:path),*) => {
            match name {
                $($n => {
                    extern "C" fn it(x: f64) -> f64 { $f(x) }
                    Some(it as *const () as usize)
                })*
                _ => None,
            }
        };
    }
    table!(
        "sin" f64::sin, "cos" f64::cos, "tan" f64::tan, "asin" f64::asin, "acos" f64::acos, "atan" f64::atan,
        "sinh" f64::sinh, "cosh" f64::cosh, "tanh" f64::tanh, "asinh" f64::asinh, "acosh" f64::acosh,
        "atanh" f64::atanh, "exp" f64::exp, "expm1" f64::exp_m1, "log" f64::ln, "log1p" f64::ln_1p,
        "log2" f64::log2, "log10" f64::log10, "cbrt" f64::cbrt,
        "round" crate::builtins::string::math_round
    )
}

/// Those of two.
pub(super) fn pure2(name: &str) -> Option<usize> {
    extern "C" fn atan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }
    extern "C" fn hypot(x: f64, y: f64) -> f64 {
        crate::builtins::string::hypot(&[x, y])
    }
    Some(match name {
        "pow" => pow as *const () as usize,
        "atan2" => atan2 as *const () as usize,
        "hypot" => hypot as *const () as usize,
        _ => return None,
    })
}

/// Those of three.
pub(super) fn pure3(name: &str) -> Option<usize> {
    extern "C" fn hypot(x: f64, y: f64, z: f64) -> f64 {
        crate::builtins::string::hypot(&[x, y, z])
    }
    (name == "hypot").then_some(hypot as *const () as usize)
}

/// Arithmetic or a comparison of whatever is there but objects.
pub(super) unsafe extern "C" fn arith(vm: *mut Vm, op: u32, a: u64, b: u64) -> u64 {
    let (x, y) = (Slot(a), Slot(b));
    let num = |s: Slot| match s {
        _ if s.is_num() => Some(s.f()),
        Slot::UNDEF => Some(f64::NAN),
        Slot::NULL | Slot::FALSE => Some(0.0),
        Slot::TRUE => Some(1.0),
        _ => None,
    };
    let (Some(p), Some(q)) = (num(x), num(y)) else {
        return if op == ARITH[0] as u32 {
            unsafe { add(vm, a, b) }
        } else {
            RETRY
        };
    };
    match ARITH[op as usize] {
        Arith::Add => Slot::num(p + q),
        Arith::Sub => Slot::num(p - q),
        Arith::Mul => Slot::num(p * q),
        Arith::Div => Slot::num(p / q),
        Arith::Mod => Slot::num(rem(p, q)),
        Arith::Lt => Slot::bool(p < q),
        Arith::Le => Slot::bool(p <= q),
        Arith::Gt => Slot::bool(p > q),
        Arith::Ge => Slot::bool(p >= q),
        Arith::StrictEq | Arith::StrictNe => return RETRY,
    }
    .0
}

/// `Arith` by number.
const ARITH: [Arith; 11] = [
    Arith::Add,
    Arith::Sub,
    Arith::Mul,
    Arith::Div,
    Arith::Mod,
    Arith::Lt,
    Arith::Le,
    Arith::Gt,
    Arith::Ge,
    Arith::StrictEq,
    Arith::StrictNe,
];

/// Whether reading `o` may call its host's hook, which is program code: the interpreter's to run, as the values of the
/// compiled frame are not on the VM's stack.
fn hooked(vm: &Vm, o: Slot) -> bool {
    o.obj()
        .is_some_and(|id| matches!(vm.heap[id as usize].kind, Kind::HostItems(..)))
}

/// `obj[key]` in general.
pub(super) unsafe extern "C" fn get_elem(vm: *mut Vm, o: u64, k: u64, site: *mut Site) -> u64 {
    let vm = unsafe { &mut *vm };
    let (o, k) = (Slot(o), Slot(k));
    unsafe { vm.jit.met(site, o) };
    if k.obj().is_some() || !(o.obj().is_some() || o.is_str()) || hooked(vm, o) {
        return RETRY;
    }
    if o.is_str() {
        vm.atoms.clear_builder(o.payload());
    }
    if k.is_str() {
        vm.atoms.clear_builder(k.payload());
    }
    match vm.op_read_elem(&o.get(), &k.get()) {
        Ok(crate::accessors::Read::Value(v)) => Slot::pack(v).0,
        _ => RETRY,
    }
}

/// `obj.key` in general.
pub(super) unsafe extern "C" fn get_prop(vm: *mut Vm, o: u64, key: Atom, site: *mut Site) -> u64 {
    let vm = unsafe { &mut *vm };
    let o = Slot(o);
    unsafe { vm.jit.met(site, o) };
    if o.is_str() {
        vm.atoms.clear_builder(o.payload());
    } else if o
        .obj()
        .is_none_or(|id| hooked(vm, o) && !vm.has_key(id, key))
    {
        return RETRY;
    }
    match vm.op_read(&o.get(), key) {
        Ok(crate::accessors::Read::Value(v)) => Slot::pack(v).0,
        _ => RETRY,
    }
}

/// `obj[key] = value` in general: 0 once done.
pub(super) unsafe extern "C" fn set_elem(
    vm: *mut Vm,
    o: u64,
    k: u64,
    v: u64,
    site: *mut Site,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let (os, ks, vs) = (Slot(o), Slot(k), Slot(v));
    unsafe { vm.jit.met(site, os) };
    let Some(id) = os.obj() else { return RETRY };
    if !ks.is_num() || vs.is_uninit() {
        return RETRY;
    }
    let Some(i) = crate::vm::fast_index(ks.f()) else {
        return RETRY;
    };
    let obj = &vm.heap[id as usize];
    match &obj.kind {
        Kind::Bytes(b) if vs.is_num() && b.elem.has_elements() && !b.elem.is_big() => {
            let b = **b;
            b.set_num(vm, i, vs.f());
            0
        }
        Kind::Array(items) if obj.flags == 0 => {
            let len = items.len();
            let hole = items.get(i).is_some_and(|s| s.is_uninit());
            if hole || i > len {
                return RETRY;
            }
            if vs.may_hold() {
                let (o, v) = (os.get(), vs.get());
                if vm.accessors_on_chain(id) || vm.check_assignment(&o, &v).is_err() {
                    return RETRY;
                }
                return match vm.op_write_elem(&o, &ks.get(), v) {
                    Ok(None) => 0,
                    _ => RETRY,
                };
            }
            if i == len {
                return if vm.array_append_slot(id, i, vs) {
                    0
                } else {
                    RETRY
                };
            }
            if let Kind::Array(items) = &mut vm.heap[id as usize].kind {
                items[i] = vs;
            }
            0
        }
        _ => RETRY,
    }
}

/// `obj.key = value` on an ordinary object with no accessors about: 0 once done.
pub(super) unsafe extern "C" fn set_prop(
    vm: *mut Vm,
    o: u64,
    key: Atom,
    v: u64,
    site: *mut Site,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let (os, vs) = (Slot(o), Slot(v));
    unsafe { vm.jit.met(site, os) };
    let Some(id) = os.obj() else { return RETRY };
    let obj = &vm.heap[id as usize];
    if !matches!(obj.kind, Kind::Ordinary)
        || obj.flags & (FROZEN | SPARSE) != 0
        || vs.is_uninit()
        || (id as usize) < vm.heap.base_len()
        || vm.accessors_on_chain(id)
    {
        return RETRY;
    }
    let (o, v) = (os.get(), vs.get());
    if vm.check_assignment(&o, &v).is_err() {
        return RETRY;
    }
    match vm.op_write(&o, key, v) {
        Ok(None) => 0,
        _ => RETRY,
    }
}

/// A new array of the `n` values at `at`.
pub(super) unsafe extern "C" fn new_array(vm: *mut Vm, at: *const Slot, n: usize) -> u64 {
    let vm = unsafe { &mut *vm };
    if !room(vm) {
        return RETRY;
    }
    let mut items = Vec::with_capacity(n);
    items.extend_from_slice(unsafe { std::slice::from_raw_parts(at, n) });
    for &s in &items {
        vm.heap.mark_contained_slot(s);
    }
    if let Some(m) = vm.heap_meter.as_deref_mut() {
        m.debt += crate::heap::ELEMENT_BYTES * n as u64;
    }
    let proto = vm.realm.array_proto;
    obj_bits(vm.alloc_checked(Obj::new_contained(Some(proto), Kind::Array(items), false)))
}

pub(super) unsafe extern "C" fn new_object(vm: *mut Vm, n: usize) -> u64 {
    let vm = unsafe { &mut *vm };
    if !room(vm) {
        return RETRY;
    }
    let id = vm.new_object_op();
    if n != 0 {
        vm.heap[id as usize].props.reserve_exact(n);
    }
    obj_bits(id)
}

pub(super) unsafe extern "C" fn define_field(vm: *mut Vm, o: u64, key: Atom, v: u64) {
    if let Some(id) = Slot(o).obj() {
        unsafe { (*vm).define_slot(id, key, Slot(v)) }
    }
}

/// `ArrayPush`: an array literal's next element.
pub(super) unsafe extern "C" fn literal_push(vm: *mut Vm, o: u64, v: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(id) = Slot(o).obj() else {
        return RETRY;
    };
    let max = vm.gc.max_array_len as usize;
    let Kind::Array(items) = &mut vm.heap[id as usize].kind else {
        return RETRY;
    };
    if items.len() >= max {
        return RETRY;
    }
    items.push(Slot(v));
    vm.heap.mark_contained_slot(Slot(v));
    0
}

/// `array.push(...)` with the `n` values at `at`, none of which is an object unless the array is new enough that
/// nothing refers to it from inside: the new length.
pub(super) unsafe extern "C" fn array_push(vm: *mut Vm, o: u64, at: *const Slot, n: usize) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(id) = Slot(o).obj() else {
        return RETRY;
    };
    let args = unsafe { std::slice::from_raw_parts(at, n) };
    if vm.heap[id as usize].flags != 0 || vm.budget <= NATIVE_FUEL + 1 {
        return RETRY;
    }
    let max = vm.gc.max_array_len as usize;
    match &vm.heap[id as usize].kind {
        Kind::Array(items) if items.len() + n <= max => {}
        _ => return RETRY,
    }
    for &s in args {
        if s.is_uninit() {
            return RETRY;
        }
        if s.may_hold()
            && vm
                .reject_circular(id, &s.get(), "Array.push result")
                .is_err()
        {
            return RETRY;
        }
    }
    for &s in args {
        vm.heap.mark_contained_slot(s);
    }
    if n > 1 {
        vm.charge_elements(n);
    }
    let Kind::Array(items) = &mut vm.heap[id as usize].kind else {
        return RETRY;
    };
    items.extend_from_slice(args);
    let len = items.len();
    spend(vm, NATIVE_FUEL);
    Slot::index(len).0
}

/// A closure of function `idx` over the `n` cells at `cells`.
pub(super) unsafe extern "C" fn closure(
    vm: *mut Vm,
    idx: u32,
    this: u64,
    cells: *const Slot,
    n: usize,
) -> u64 {
    let vm = unsafe { &mut *vm };
    if !room(vm) {
        return RETRY;
    }
    let proto = vm.protos[idx as usize].clone();
    let upvals: std::sync::Arc<[u32]> = if n == 0 {
        vm.no_upvals.clone()
    } else {
        unsafe { std::slice::from_raw_parts(cells, n) }
            .iter()
            .map(|c| c.0 as u32)
            .collect()
    };
    let fp = vm.realm.function_proto;
    obj_bits(vm.alloc_checked(Obj::new(
        Some(fp),
        Kind::Closure(Box::new(crate::object::Closure {
            proto,
            upvals,
            this: Slot(this),
            home: Slot::UNDEF,
            fields: Slot::UNDEF,
        })),
    )))
}

pub(super) unsafe extern "C" fn new_cell(vm: *mut Vm) -> u64 {
    unsafe { (*vm).new_cell() }
}

/// The collector's barrier for a write to a cell, while it marks.
pub(super) unsafe extern "C" fn cell_barrier(vm: *mut Vm, c: usize) {
    unsafe { (*vm).gc_cell_write(c) }
}

/// The collector's barrier for a write to an object, while it marks.
pub(super) unsafe extern "C" fn object_barrier(vm: *mut Vm, o: u64) {
    if let Some(id) = Slot(o).obj() {
        let vm = unsafe { &mut *vm };
        let _ = &mut vm.heap[id as usize];
    }
}

pub(super) unsafe extern "C" fn clear_builder(vm: *mut Vm, s: u64) {
    if Slot(s).is_str() {
        unsafe { (*vm).atoms.clear_builder(Slot(s).payload()) }
    }
}

/// `+` on strings and numbers.
pub(super) unsafe extern "C" fn add(vm: *mut Vm, a: u64, b: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let plain = |s: Slot| s.is_num() || s.is_str();
    if !plain(Slot(a)) || !plain(Slot(b)) {
        return RETRY;
    }
    for s in [Slot(a), Slot(b)] {
        if s.is_str() {
            vm.atoms.clear_builder(s.payload());
        }
    }
    match vm.add(Slot(a).get(), Slot(b).get()) {
        Ok(v) => Slot::pack(v).0,
        Err(_) => RETRY,
    }
}

/// The string a template makes of a string or number.
pub(super) unsafe extern "C" fn to_str(vm: *mut Vm, a: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let s = Slot(a);
    if s.is_str() {
        return a;
    }
    if s.obj().is_some() || s.is_big() || s.is_uninit() {
        return RETRY;
    }
    match vm.string_of(&s.get()) {
        Ok(id) => Slot::pack(Value::Str(id)).0,
        Err(_) => RETRY,
    }
}

/// The `n` strings at `at` as one.
pub(super) unsafe extern "C" fn concat(vm: *mut Vm, at: *const Slot, n: usize) -> u64 {
    let vm = unsafe { &mut *vm };
    let slots = unsafe { std::slice::from_raw_parts(at, n) };
    if !slots.iter().all(|s| s.is_str()) {
        return RETRY;
    }
    let mut parts = std::mem::take(&mut vm.concat_parts);
    parts.extend(slots.iter().map(|s| s.payload()));
    let len: usize = parts.iter().map(|p| vm.atoms.get(*p).len()).sum();
    let v = if len <= crate::ops::MAX_STRING_LEN {
        vm.concat_strs_checked(&parts)
    } else {
        Value::Uninit
    };
    parts.clear();
    vm.concat_parts = parts;
    match v {
        Value::Uninit => RETRY,
        v => Slot::pack(v).0,
    }
}

pub(super) unsafe extern "C" fn type_of(vm: *mut Vm, a: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let t = vm.type_of(&Slot(a).get());
    Slot::pack(vm.static_str(t)).0
}

/// `===`, as 0 or 1.
pub(super) unsafe extern "C" fn strict_eq(vm: *mut Vm, a: u64, b: u64) -> u64 {
    let (a, b) = (Slot(a), Slot(b));
    if a.is_num() && b.is_num() {
        (a.f() == b.f()) as u64
    } else if a.0 == b.0 {
        1
    } else if a.is_str() && b.is_str() {
        unsafe { (*vm).str_eq(a.payload(), b.payload()) as u64 }
    } else {
        // Two objects for equal BigInts are equal by value.
        unsafe { (*vm).strict_eq(&a.get(), &b.get()) as u64 }
    }
}

pub(super) unsafe extern "C" fn truthy(vm: *mut Vm, a: u64) -> u64 {
    unsafe { (*vm).truthy(&Slot(a).get()) as u64 }
}

/// The unit for the closure at `at`, called with the `argc` arguments after its receiver, made ready to enter: 0 when
/// the interpreter must make the call.
pub(super) unsafe extern "C" fn callee(
    vm: *mut Vm,
    at: *mut Slot,
    argc: usize,
    site: *mut Site,
) -> u64 {
    let vm = unsafe { &mut *vm };
    unsafe { vm.jit.met(site, *at) };
    let Some(id) = unsafe { *at }.obj() else {
        return 0;
    };
    let Kind::Closure(c) = &vm.heap[id as usize].kind else {
        return 0;
    };
    // Callers have room for this many parameters.
    if !super::unit::callable(&c.proto) || c.proto.nparams > 128 {
        return 0;
    }
    if c.proto.is_arrow {
        unsafe { *at.add(1) = c.this };
    }
    for i in argc..c.proto.nparams as usize {
        unsafe { *at.add(2 + i) = Slot::UNDEF };
    }
    let proto = c.proto.clone();
    vm.jit.any_cell(&proto) as u64
}

/// Calls a built-in `unit::pure_native` allows, with its receiver and `n` arguments at `at`.
pub(super) unsafe extern "C" fn call_native(
    vm: *mut Vm,
    callee: u64,
    at: *const Slot,
    n: usize,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(id) = Slot(callee).obj() else {
        return RETRY;
    };
    let Kind::Native { f, .. } = vm.heap[id as usize].kind else {
        return RETRY;
    };
    if n > 8 || !room(vm) || vm.budget <= NATIVE_FUEL + 1 {
        return RETRY;
    }
    let mut args = [Value::Undef; 8];
    let slots = unsafe { std::slice::from_raw_parts(at, n + 1) };
    match slots[0].obj().map(|o| &vm.heap[o as usize].kind) {
        Some(Kind::Array(_) | Kind::Map(_) | Kind::Set(_)) => {}
        Some(Kind::Bytes(b)) if b.elem == crate::builtins::bytes::Elem::DataView
            && crate::builtins::typed::scalar_view_call(vm, id)
            && slots[1..].iter().all(|s| s.is_num() || matches!(*s, Slot::TRUE | Slot::FALSE | Slot::UNDEF)) => {}
        // A string's method converts its arguments, which may call the program.
        None if slots[0].is_str() && slots.iter().all(|s| s.is_num() || s.is_str()) => {}
        _ => return RETRY,
    }
    for (a, s) in args.iter_mut().zip(&slots[1..]) {
        if s.is_str() {
            vm.atoms.clear_builder(s.payload());
        }
        *a = s.get();
    }
    // What a call from the interpreter leaves behind (`call_native_op`).
    vm.host.meter.counted = true;
    vm.reads.fault = None;
    let r = f(vm, slots[0].get(), &args[..n], id);
    debug_assert!(!vm.entered && vm.convert_req.is_none());
    match r {
        Ok(v) => {
            vm.native_spent();
            Slot::pack(v).0
        }
        Err(_) => RETRY,
    }
}

/// Opens an array for `for...of` or destructuring.
pub(super) unsafe extern "C" fn open_array(vm: *mut Vm, v: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(target) = Slot(v).obj() else {
        return RETRY;
    };
    if !room(vm) {
        return RETRY;
    }
    let array = matches!(vm.heap[target as usize].kind, Kind::Array(_));
    let bytes = matches!(vm.heap[target as usize].kind, Kind::Bytes(_));
    if !(array && vm.array_walked(target)
        || bytes && vm.walks(&Value::Obj(target))
            && crate::builtins::bytes::has_builtin_values(vm, target))
    {
        return RETRY;
    }
    match vm.get_iterator(&Value::Obj(target)) {
        Ok(it) => {
            vm.opened_next = None;
            Slot::pack(it).0
        }
        Err(_) => RETRY,
    }
}

/// The next element of an array iterator, or `STEP_DONE`.
pub(super) unsafe extern "C" fn step_array(vm: *mut Vm, it: u64, next: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(id) = Slot(it).obj() else {
        return RETRY;
    };
    if matches!(vm.heap[id as usize].kind, Kind::ExoticIter { .. }) {
        return crate::builtins::iterator::numeric_step(vm, id, Slot(next).get())
            .map_or(RETRY, |v| v.map_or(STEP_DONE, |v| Slot::pack(v).0));
    }
    let Kind::ArrayIter {
        target,
        pos,
        kind: IterKind::Values,
    } = vm.heap[id as usize].kind
    else {
        return RETRY;
    };
    // An element read while the collector marks was in its snapshot, and the write below traces the iterator first.
    if Slot(next) != Slot::UNDEF {
        return RETRY;
    }
    let o = &vm.heap[target as usize];
    let Kind::Array(items) = &o.kind else {
        return RETRY;
    };
    if o.flags & SPARSE != 0 {
        return RETRY;
    }
    let (r, at) = match items.get(pos as usize) {
        Some(s) if s.is_uninit() => return RETRY,
        Some(s) => (s.0, pos.saturating_add(1)),
        None => (STEP_DONE, u32::MAX),
    };
    if let Kind::ArrayIter { pos, .. } = &mut vm.heap[id as usize].kind {
        *pos = at;
    }
    r
}

/// Whether `it` needs nothing done to be closed: 0 then.
pub(super) unsafe extern "C" fn close_array(vm: *mut Vm, it: u64) -> u64 {
    let vm = unsafe { &*vm };
    match Slot(it).obj().map(|id| &vm.heap[id as usize].kind) {
        None if Slot(it) == Slot::UNDEF => 0,
        Some(Kind::ArrayIter { .. } | Kind::MapIter { .. }) => 0,
        _ => RETRY,
    }
}

impl Slot {
    /// Whether writing this into an object asks more than a plain store: an object, or a BigInt, which is one.
    #[inline(always)]
    fn may_hold(self) -> bool {
        self.obj().is_some() || self.is_big()
    }
}
