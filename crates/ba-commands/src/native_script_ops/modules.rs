//! The run's modules. The builtins ("bpy", "mathutils", "bpy_extras.object_utils", "bl_ops")
//! are this host's own sources, precompiled during the build; every other specifier goes to the
//! session's module loader (files under the module paths, confined and bounded).

use super::origin::{ScriptOrigin, denied};
use crate::handlers::script_modules::{self, Loader, Roots, SourceLimits, Stats};
use psychoscript::{CompiledModule, Extension, Limits, ProgramOptions, Runtime};
use psychoscript_std::modules::{LoadedModule, ModuleLoader, Modules};
use std::path::Path;
use std::sync::{Arc, LazyLock, OnceLock};

#[path = "builtin_source.rs"]
mod builtin_source;
use builtin_source::{BL_OPS_PROGRAM_ID, BUILTINS, Compiled, source};

/// The program's first line: it imports the builtins, so their one instance in the run is the
/// program's, and makes the program's conveniences globals (D, C, bpy, mathutils and its types,
/// globalThis), which the program may shadow.
pub(super) const STUB: &str = concat!(
    r#"import * as __ba_bpy from "bpy"; import * as __ba_mathutils from "mathutils"; "#,
    r#"__rna.global("D", __ba_bpy.data); __rna.global("C", __ba_bpy.context); __rna.global("bpy", __ba_bpy.default); "#,
    r#"__rna.global("mathutils", __ba_mathutils.default); __rna.global("Vector", __ba_mathutils.Vector); "#,
    r#"__rna.global("Matrix", __ba_mathutils.Matrix); __rna.global("Euler", __ba_mathutils.Euler); "#,
    r#"__rna.global("Quaternion", __ba_mathutils.Quaternion); __rna.global("Color", __ba_mathutils.Color); "#,
    r#"if (__ext !== undefined) ba.extensions = Object.freeze({ asset: (s, name) => __ext.asset(s, name), list: (o) => __ext.list(o), describe: (s, o) => __ext.describe(s, o), load: async (s) => { if (typeof s !== "string" || !s.startsWith("ext:")) throw new TypeError("ba.extensions.load: expected ext:<32hex>"); return await import(s); }, use: async (p, input) => { if (typeof p === "string") { const api = await import(p.startsWith("ext:") ? p : __ext.selector(p)); return (await api.submit(input === undefined ? {} : input)).output; } if (p && typeof p.id === "string" && typeof p.op === "string" && p.module === undefined) { const api = await import(__ext.selector(p.id + '#' + p.op)); return await api.submit(p.input === undefined ? {} : p.input); } if (!p || typeof p !== "object" || typeof p.module !== "string" || !p.module.startsWith("ext:")) throw new TypeError("ba.extensions.use: expected id#operation, {id,op,input} or {module,input}"); const m = await import(p.module); return await m.submit(p.input); } }); "#,
    r#"if (typeof ba !== "undefined" && ba.anim && typeof ba.anim.fullbody_ik === "function" && typeof ba.anim.solve_fullbody_ik !== "function") { ba.anim.solve_fullbody_ik = ba.anim.fullbody_ik; } __rna.global("globalThis", __rna.hi(Object.prototype, __rna.gget, __rna.gset));"#,
);

/// The lines of the stub, which errors subtract from a program's own line numbers.
pub(super) const STUB_LINES: u32 = 1;

/// Source introspection is independent of module compilation in the daemon.
pub(super) fn sources() -> &'static [(&'static str, String)] {
    static SOURCES: LazyLock<Vec<(&'static str, String)>> =
        LazyLock::new(|| BUILTINS.into_iter().map(|id| (id, source(id))).collect());
    &SOURCES
}

/// Whether a stack frame's file is one of this host's modules rather than the program's.
pub(super) fn builtin_frame(file: &str) -> bool {
    BUILTINS.contains(&file) || builtin_source::BOOTS.contains(&file)
        || file == builtin_source::OPERATORS || file == "fs" || file.starts_with("std:")
}

fn compiled(id: &str) -> Result<&'static (CompiledModule, bool), String> {
    macro_rules! builtin {
        ($name:literal) => {{
            static MODULE: OnceLock<Option<(CompiledModule, bool)>> = OnceLock::new();
            MODULE.get_or_init(|| {
                let (flag, code) = include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".psbc")).split_first()?;
                Some((CompiledModule::from_bytes(code).ok()?, *flag != 0))
            }).as_ref()
        }};
    }
    let module = match id {
        "bpy" => builtin!("bpy"),
        "mathutils" => builtin!("mathutils"),
        "bmesh" => builtin!("bmesh"),
        "bpy_extras.object_utils" => builtin!("bpy_extras.object_utils"),
        "bl_ops" => builtin!("bl_ops"),
        "bl_ops.program" => builtin!("bl_ops.program"),
        "bl_ui" => builtin!("bl_ui"),
        _ => None,
    };
    if let Some(module) = module {
        return Ok(module);
    }
    static FALLBACK: LazyLock<Result<Compiled, String>> = LazyLock::new(builtin_source::compile);
    FALLBACK.as_ref().map_err(Clone::clone)?.get(id)
        .ok_or_else(|| format!("builtin module '{id}' was not compiled"))
}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

#[cfg(test)]
pub(super) fn prelude_private_dependencies() -> std::collections::BTreeSet<String> {
    use psychoscript::Extension;
    struct Builtins;
    impl ModuleLoader for Builtins {
        fn load(&self, _: Option<&str>, id: &str) -> Result<Option<LoadedModule>, String> {
            if !BUILTINS.contains(&id) {
                return Ok(None);
            }
            let (module, has_tla) = compiled(id)?;
            Ok(Some(LoadedModule::Compiled { id: id.to_owned(), module: module.clone(), has_tla: *has_tla }))
        }
    }

    let modules = Modules::new(Builtins);
    let mut globals = std::collections::BTreeSet::new();
    let add = |globals: &mut std::collections::BTreeSet<String>, name: &str| {
        if name.starts_with("__") {
            globals.insert(name.to_owned());
        }
    };

    let source = format!("{STUB} {}\nreturn 0;", super::shape::BIND);
    let entry = modules.prepare_entry(&source, "<prelude audit>", false)
        .unwrap().compile(&Runtime::make()).unwrap();
    for name in entry.global_identifiers() {
        add(&mut globals, name);
    }
    for id in BUILTINS {
        for name in compiled(id).unwrap().0.global_identifiers() {
            add(&mut globals, name);
        }
    }
    let factories = [
        include_bytes!(concat!(env!("OUT_DIR"), "/mathutils.boot.psbc")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/bpy.boot.psbc")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/bl_ops.boot.psbc")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/shape.psbc")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/native_compat.psbc")).as_slice(),
    ];
    for module in factories.into_iter().map(|bytes| CompiledModule::from_bytes(bytes).unwrap())
        .chain(modules.boot_modules())
    {
        for name in module.global_identifiers() {
            add(&mut globals, name);
        }
    }
    globals
}

#[cfg(test)]
pub(super) fn boot_heap_bytes() -> usize {
    RUNTIME.get().and_then(|runtime| runtime.as_ref().ok())
        .map_or(0, |runtime| runtime.retained_bytes_dedup(&mut Default::default()))
}

/// A fresh VM for every run, with the immutable tables and bytecode of the
/// built-ins shared for the life of the process.
pub(super) fn runtime(modules: &Modules) -> Result<Runtime, String> {
    RUNTIME.get_or_init(|| {
        let mut boot = [
            include_bytes!(concat!(env!("OUT_DIR"), "/mathutils.boot.psbc")).as_slice(),
            include_bytes!(concat!(env!("OUT_DIR"), "/bpy.boot.psbc")).as_slice(),
        ].into_iter().map(CompiledModule::from_bytes)
            .collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())?;
        boot.extend(modules.boot_modules());
        Ok(Runtime::make().boot_modules(boot).offload(false))
    }).clone()
}

pub(super) fn prewarm() {
    struct BuiltinsOnly;
    impl ModuleLoader for BuiltinsOnly {
        fn load(&self, _: Option<&str>, _: &str) -> Result<Option<LoadedModule>, String> {
            Ok(None)
        }
    }
    // A thread that cannot start leaves the work to the first script.
    let _ = std::thread::Builder::new().name("ba-script-prewarm".into()).spawn(|| {
        prepare_prelude();
        let _ = compiled("bl_ui");
        super::ui::prewarm();
        if let Ok(runtime) = runtime(&Modules::new(BuiltinsOnly))
            && let Ok(program) = runtime.compile("0")
        {
            // Starting a program, without running it, builds the cached boot image.
            drop(runtime.program(&program, &ProgramOptions::new()));
        }
    });
}

pub(super) fn load_operators() -> psychoscript::HostValue {
    use psychoscript::HostValue;
    static MODULE: OnceLock<Result<CompiledModule, String>> = OnceLock::new();
    HostValue::Function(super::host::direct(|ctx, _| {
        let module = MODULE.get_or_init(|| {
            if [
                ("BLENDER_SYSTEM_DATAFILES", option_env!("BLENDER_SYSTEM_DATAFILES")),
                ("BLENDER_SYSTEM_RESOURCES", option_env!("BLENDER_SYSTEM_RESOURCES")),
            ].into_iter().all(|(key, built)| {
                std::env::var_os(key).as_deref() == built.map(std::ffi::OsStr::new)
            }) {
                CompiledModule::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/bl_ops.boot.psbc")))
                    .map_err(|error| error.to_string())
            } else {
                // An install can have different shipped assets than the build host.
                builtin_source::operator_module()
            }
        }).as_ref().map_err(|error| ctx.error(error))?;
        ctx.eval_compiled(module)
    }))
}

pub(super) fn knows_js_operator() -> psychoscript::HostValue {
    use psychoscript::HostValue;
    HostValue::Function(super::host::pure(|args, _| {
        let known = match args.first() {
            Some(HostValue::String(id)) => ba_bl_ops::is_native_bl_op(&id.to_string_lossy()),
            _ => false,
        };
        Ok(known.into())
    }))
}

pub(super) fn prepare_prelude() {
    for name in ["bpy", "mathutils", "bl_ops"] {
        let _ = compiled(name);
    }
}

/// The builtins first, then the session's loader for everything else.
struct NativeLoader {
    files: Arc<Loader>,
    /// The origin of a program the .blend carries: it imports no extension.
    confined: Option<ScriptOrigin>,
}

impl ModuleLoader for NativeLoader {
    fn load(
        &self,
        referrer: Option<&str>,
        specifier: &str,
    ) -> Result<Option<LoadedModule>, String> {
        // The table itself is imported by bpy and by the module a program gets in its place.
        let specifier = match (specifier, referrer) {
            ("bl_ops", Some("bpy" | BL_OPS_PROGRAM_ID)) => specifier,
            ("bl_ops", _) => BL_OPS_PROGRAM_ID,
            _ => specifier,
        };
        if BUILTINS.contains(&specifier) {
            let (module, has_tla) = compiled(specifier)?;
            return Ok(Some(LoadedModule::Compiled {
                id: specifier.to_string(),
                module: module.clone(),
                has_tla: *has_tla,
            }));
        }
        // An `ext:` specifier, and every import an extension's own module makes, is served from
        // the verified pins by the session's loader, never from the module paths.
        let extension =
            |id: &str| id.starts_with("ext:") || id.starts_with(ba_ext::EXT_FILE_PREFIX);
        if let Some(origin) = self.confined
            && (extension(specifier)
                || referrer.is_some_and(extension)
                || ba_ext::Registry::is_default(specifier))
        {
            return Err(denied(
                "import an extension",
                origin,
                "an extension runs with the session's authority, which a program carried in a .blend does not have",
            )
            .message);
        }
        self.files.load(referrer, specifier)
    }

    fn on_compiled(&self, id: &str, module: &CompiledModule, has_tla: bool) {
        self.files.on_compiled(id, module, has_tla);
    }
}

/// What a run's imports cost.
pub(super) struct Imports {
    files: Arc<Loader>,
}

impl Imports {
    pub(super) fn stats(&self) -> Stats {
        self.files.stats()
    }
}

/// The module system of one run: the builtins, the extensions `registry` pins and the files
/// under `roots`. The loader behind it is kept per combination of these, so a module compiled
/// for one run is not compiled again for the next.
pub(super) fn system(
    roots: &Roots,
    entry: Option<&Path>,
    limits: SourceLimits,
    registry: &ba_ext::Registry,
    unbound_lockfile: Option<&Path>,
    origin: ScriptOrigin,
) -> (Modules, Imports) {
    let (_, files) = script_modules::modules(roots, entry, limits, registry, unbound_lockfile);
    files.begin();
    let modules = Modules::new(NativeLoader {
        files: Arc::clone(&files),
        confined: origin.is_file_carried().then_some(origin),
    })
    .with_limits(Limits {
        // The entry is the program plus the stub; a module file is bounded by the loader.
        max_source_bytes: Some(limits.entry),
        ..Limits::default()
    });
    (modules, Imports { files })
}

/// Whether a program file is erasable TypeScript by its name.
pub(super) fn is_typescript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "mts")
    )
}
