//! Machine code for the program's hot functions and loops (Baku's addition to the vendored crate).
//!
//! The interpreter stays the reference: compiled code handles only the paths whose outcome is plain data flow. Wherever
//! an instruction would throw, call back into the program, run the collector, run out of fuel or stop for a suspend, and
//! wherever a value is not what the code was compiled for, the code leaves at the *start* of that instruction with
//! nothing done yet, its values are written back to the VM's stack, and the interpreter runs the instruction itself. So
//! errors, their places, limits and suspends are the interpreter's own, and no compiled code is ever on the native stack
//! while the interpreter, a built-in that calls back, or the collector runs.
//!
//! A unit is one function (or one loop of it, entered at its head) as `compile` translates it, small callees included.

#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod analysis;
#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod compile;
#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod helpers;
#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod ops;
#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod unit;
#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod work;

#[cfg(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) use unit::*;

/// How often a function ran, shared by the VMs that share its code: a hint, never copied.
#[derive(Default)]
pub(crate) struct Hot(std::sync::atomic::AtomicU32);

impl Clone for Hot {
    fn clone(&self) -> Hot {
        Hot::default()
    }
}

impl std::fmt::Debug for Hot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hot")
    }
}

impl Hot {
    /// Counts `weight` more; whether the function is hot.
    #[inline(always)]
    pub(crate) fn warm(&self, weight: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let n = self.0.load(Relaxed);
        if n >= HOT {
            return true;
        }
        self.0.store(n + weight, Relaxed);
        false
    }

    /// Has the function count `turns` more before it is hot again.
    pub(crate) fn cool(&self, turns: u32) {
        self.0.store(HOT - turns.min(HOT), std::sync::atomic::Ordering::Relaxed);
    }
}

/// The count at which a function is compiled: a loop's turn is 1, a call `CALL`.
const HOT: u32 = 1500;
pub(crate) const CALL: u32 = 10;

/// What the interpreter does after `Vm::jit_enter`.
pub(crate) enum Entered {
    /// Nothing ran.
    Stay,
    /// The frames changed.
    Again,
    /// The run's base frame returned this.
    Return(crate::value::Slot),
}

#[cfg(not(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod off {
    use super::Entered;
    use crate::bytecode::FuncProto;
    use crate::vm::Vm;

    #[derive(Default)]
    pub(crate) struct Jit {
        pub on: bool,
        pub skip: bool,
        pub stale: bool,
    }

    impl Jit {
        pub(crate) fn pins(&self) -> impl Iterator<Item = crate::value::Id> + '_ {
            std::iter::empty()
        }
    }

    impl Vm {
        pub(crate) fn jit_enter(&mut self, _: usize, _: &FuncProto, _: usize, _: bool) -> Entered {
            Entered::Stay
        }

        pub(crate) fn jit_reset(&mut self) {}
    }
}

#[cfg(not(all(
    feature = "jit",
    not(feature = "labels"),
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub(crate) use off::*;
