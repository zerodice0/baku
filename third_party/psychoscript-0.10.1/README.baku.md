# psychoscript 0.10.1, vendored with two changes

The crate as published on crates.io (psychoscript 0.10.1, `.crate` sha256
`e0c4b1828b1f810a15855a3739f1e91f0596ab2b05dae54088b387aaeb2e1b75`), licences kept, used
through `[patch.crates-io]` in the workspace `Cargo.toml`.

## String length

`src/ops.rs`:

```diff
-pub const MAX_STRING_LEN: usize = 1 << 24;
+pub const MAX_STRING_LEN: usize = (1 << 29) - 24;
```

Scripts read and write Blender-sized JSON (31 MB and more). The published limit of 16 Mi code
units makes `JSON.stringify` throw `RangeError: Invalid string length`. The new limit is V8's;
what a run may actually hold stays bounded by `Limits::max_heap_bytes`.

## Machine code for hot functions

`src/jit/` compiles the functions and loops a program spends its time in with Cranelift, behind the
feature `jit` (x86-64 and AArch64). The interpreter stays the reference: compiled code handles
only plain data flow and leaves at the start of any instruction that would throw, call back, collect,
run out of fuel or stop, so results, errors, limits and suspends are the interpreter's own. See the
comment in `src/jit/mod.rs`. `BAKU_SCRIPT_JIT=0` in the environment turns it off. Where the system
gives no executable memory, everything is interpreted.

The rest of the crate changes only to carry it: the hot counters and the entry in `src/vm.rs`, the
layout of `Props` and `Kind` in `src/object.rs`, a count of writes to the runtime's own objects, and
some visibilities.

## Removal

Drop this directory and the `[patch.crates-io]` entry once an upstream release raises or exposes the
string limit and runs hot numeric code at machine speed.
