# psychoscript 0.10.1, vendored with one change

The crate as published on crates.io (psychoscript 0.10.1, `.crate` sha256
`e0c4b1828b1f810a15855a3739f1e91f0596ab2b05dae54088b387aaeb2e1b75`), licences kept, used
through `[patch.crates-io]` in the workspace `Cargo.toml`.

## The change

`src/ops.rs`:

```diff
-pub const MAX_STRING_LEN: usize = 1 << 24;
+pub const MAX_STRING_LEN: usize = (1 << 29) - 24;
```

Nothing else differs from the published crate.

## Why

Scripts read and write Blender-sized JSON (31 MB and more). The published limit of 16 Mi code
units makes `JSON.stringify` throw `RangeError: Invalid string length`. The new limit is V8's;
what a run may actually hold stays bounded by `Limits::max_heap_bytes`.

## Removal

Drop this directory and the `[patch.crates-io]` entry once an upstream release raises the limit
or makes it configurable.
