//! Sources and bytecode compilation shared by the build script and runtime fallback.
use psychoscript::{CompiledModule, Limits, Runtime};
use psychoscript_std::modules::{LoadedModule, ModuleLoader, Modules};
use std::{collections::HashMap, sync::{Arc, Mutex}};

const BPY: &str = concat!(
    include_str!("bpy.js"), "\n",
    include_str!("bpy/render.js"), "\n",
    include_str!("bpy/freestyle.js"), "\n",
    include_str!("bpy/modifiers.js"), "\n",
    include_str!("bpy/geometry.js"), "\n",
    include_str!("bpy/mesh_edit.js"), "\n",
    include_str!("bpy/apimesh.js"), "\n",
    include_str!("bpy/animation.js"), "\n",
    include_str!("bpy/library.js"), "\n",
    include_str!("bpy/vse.js"), "\n",
    include_str!("bpy/particles.js"), "\n",
    include_str!("bpy/grease_pencil.js"), "\n",
    include_str!("bpy/apidata.js"),
);
const MATHUTILS: &str = include_str!("../handlers/mathutils.js");
const BMESH: &str = include_str!("bmesh.js");
const BPY_EXTRAS_OBJECT_UTILS: &str = include_str!("../handlers/bpy_extras_object_utils.js");
// Blender's interface classes and the runtime that records their layouts.
const BL_UI: &str = concat!(
    include_str!("ui/runtime.js"), "\n",
    include_str!("ui/bl_ui.js"), "\n",
    include_str!("ui/storm.js"), "\n",
    // Draw code Blender has in C++: its layout API, the templates and the translated panels.
    include_str!("ui/cpp_runtime.js"), "\n",
    include_str!("ui/cpp_templates.js"), "\n",
    include_str!("ui/cpp_operators.js"), "\n",
    include_str!("ui/bl_cpanels.js"),
);

// "bl_ops" as a program imports it: the run's operator table, bound to bpy.
const BL_OPS_PROGRAM: &str = r#"import { __table_has as has, __table_call as call, __table_poll as poll } from "bpy";
import { register, install_specs, object_data_add, add_object_align_init, report_warning, warnings, drain_warnings } from "bl_ops";
function bind() { throw new Error("bl_ops.bind: the operator table is bound to this run's bpy"); }
export { bind, register, has, poll, call, install_specs, object_data_add, add_object_align_init, report_warning, warnings, drain_warnings };
"#;
pub(super) const BL_OPS_PROGRAM_ID: &str = "bl_ops.program";
pub(super) const BUILTINS: [&str; 7] = [
    "bpy", "mathutils", "bmesh", "bpy_extras.object_utils", "bl_ops", BL_OPS_PROGRAM_ID, "bl_ui",
];

pub(super) fn source(id: &str) -> String {
    match id {
        "bpy" => BPY.to_owned(),
        "mathutils" => MATHUTILS.to_owned(),
        "bmesh" => BMESH.to_owned(),
        "bpy_extras.object_utils" => BPY_EXTRAS_OBJECT_UTILS.to_owned(),
        "bl_ops" => ba_bl_ops::js_module_source(),
        BL_OPS_PROGRAM_ID => BL_OPS_PROGRAM.to_owned(),
        "bl_ui" => BL_UI.to_owned(),
        _ => unreachable!("unknown builtin module"),
    }
}

pub(super) type Compiled = HashMap<&'static str, (CompiledModule, bool)>;

pub(super) const BOOTS: [&str; 2] = ["mathutils.boot", "bpy.boot"];
pub(super) const OPERATORS: &str = "bl_ops.boot";

const MATHUTILS_EXPORTS: &str = "Vector, Matrix, Euler, Quaternion, Color";
const OPS_EXPORTS: &str = "bind, register, has, poll, call, install_specs, object_data_add, add_object_align_init, report_warning, warnings, drain_warnings";
const BPY_EXPORTS: &str = "data, context, ops, path, app, types, utils, __table_has, __table_call, __table_poll, __ui_pack, __ui_meta, __ui_presets, __ui_region_categories, __track_origins, __wrap";

fn export_aliases(block: &str) -> String {
    block.split(',').filter_map(|item| {
        let item = item.trim();
        if item.is_empty() {
            return None;
        }
        Some(match item.split_once(" as ") {
            Some((local, public)) => format!("{public}: {local}"),
            None => item.to_owned(),
        })
    }).collect::<Vec<_>>().join(", ")
}

/// The shared VM image contains bpy's prototypes and functions. Only the
/// module bindings, host objects and RNA roots are installed for each run.
#[allow(dead_code)] // Only build.rs calls this: these two factories depend on no install paths.
pub(super) fn boot_modules() -> Result<Vec<CompiledModule>, String> {
    let (mathutils, _) = MATHUTILS.split_once("\nconst __MU = __initialize_mathutils(__rna);")
        .ok_or("mathutils exports changed")?;
    let mathutils = format!("{mathutils}\nreturn {{__baku_bind_mathutils: __initialize_mathutils}};");

    let (before_bpy, exports) = BPY.split_once("export {")
        .ok_or("bpy exports changed")?;
    let (exports, tail) = exports.split_once("};\nexport default ")
        .ok_or("bpy exports changed")?;
    let (default, tail) = tail.split_once(";\n")
        .ok_or("bpy default export changed")?;
    let body = before_bpy.replace(
        "import { Vector as __Vector, Matrix as __Matrix, Euler as __Euler, Quaternion as __Quaternion, Color as __Color } from \"mathutils\";",
        "let __Vector, __Matrix, __Euler, __Quaternion, __Color;",
    ).replace(
        "import { bind as __blops_bind, has as __blops_has, poll as __blops_poll, call as __blops_call, warnings as __blops_take_warnings, report_warning as __blops_report_warning } from \"bl_ops\";",
        "let __blops_bind, __blops_has, __blops_poll, __blops_call, __blops_take_warnings, __blops_report_warning;",
    );
    let bpy = format!(r#"{body}{tail}
return {{__baku_bind_bpy: function (__rna, fs, math, operators) {{
    if (__host !== undefined) throw new Error("bpy is already bound");
    ({{ Vector: __Vector, Matrix: __Matrix, Euler: __Euler, Quaternion: __Quaternion, Color: __Color }} = math);
    ({{ bind: __blops_bind, has: __blops_has, poll: __blops_poll, call: __blops_call, warnings: __blops_take_warnings, report_warning: __blops_report_warning }} = operators);
    const bpy = {default};
    return {{{}, default: bpy}};
}}}};"#, export_aliases(exports));

    let runtime = Runtime::make().limits(Limits {
        max_source_bytes: Some(4 << 20),
        ..Limits::default()
    });
    [mathutils, bpy].into_iter().zip(BOOTS).map(|(code, name)| {
        runtime.compile_module(&code, name)
            .map_err(|error| format!("script boot module {name}: {}", error.message))
    }).collect()
}

pub(super) fn operator_module() -> Result<CompiledModule, String> {
    let operators = source("bl_ops");
    let (body, exports) = operators.split_once("export {").ok_or("bl_ops exports changed")?;
    let (exports, tail) = exports.split_once("};").ok_or("bl_ops exports changed")?;
    let body = body
        .replace(
            "import { Vector, Matrix, Euler, Quaternion } from \"mathutils\";",
            "const { Vector, Matrix, Euler, Quaternion } = math;",
        )
        .replace("const __bl_parse = JSON.parse;", "const __bl_parse = parse;");
    let code = format!("return function (math, Map, parse) {{{body}{}{tail}\nreturn {{{}}};\n}};",
        "\n".repeat(exports.lines().count() + 1), export_aliases(exports));
    Runtime::make().limits(Limits { max_source_bytes: Some(4 << 20), ..Limits::default() })
        .compile_module(&code, OPERATORS)
        .map_err(|error| format!("script operators: {}", error.message))
}

fn runtime_source(id: &str) -> String {
    let (setup, exports, default) = match id {
        "mathutils" => ("const __rs = __baku_bind_mathutils(__rna);", MATHUTILS_EXPORTS, "export default __rs;"),
        "bl_ops" => (include_str!("operator_bindings.js"), OPS_EXPORTS, ""),
        "bpy" => ("import * as math from \"mathutils\"; import * as operators from \"bl_ops\"; const __rs = __baku_bind_bpy(__rna, fs, math, operators);", BPY_EXPORTS, "export default __rs.default;"),
        _ => return source(id),
    };
    let mut code = format!("{setup}\n");
    for name in exports.split(", ") {
        code.push_str(&format!("export const {name} = __rs.{name};\n"));
    }
    code.push_str(default);
    code
}

/// The supplied operator source captures the current install's datafile roots.
pub(super) fn compile() -> Result<Compiled, String> {
    struct Builtins {
        out: Mutex<Compiled>,
    }
    impl ModuleLoader for Builtins {
        fn load(&self, _referrer: Option<&str>, specifier: &str) -> Result<Option<LoadedModule>, String> {
            Ok(BUILTINS.contains(&specifier).then(|| LoadedModule::Source {
                id: specifier.to_owned(),
                code: runtime_source(specifier),
                typescript: false,
            }))
        }

        fn on_compiled(&self, id: &str, module: &CompiledModule, has_tla: bool) {
            if let Some(&name) = BUILTINS.iter().find(|&&name| name == id) {
                self.out.lock().unwrap_or_else(|e| e.into_inner()).insert(name, (module.clone(), has_tla));
            }
        }
    }
    let loader = Arc::new(Builtins { out: Mutex::new(HashMap::new()) });
    let system = Modules::from_arc(loader.clone()).with_limits(Limits {
        max_source_bytes: Some(4 << 20),
        ..Limits::default()
    });
    let entry: String = BUILTINS.iter().map(|id| format!("import {id:?};\n")).collect();
    system.prepare_entry(&entry, "<baku-builtins>", false)
        .map_err(|error| format!("builtin modules: {error}"))?;
    let compiled = std::mem::take(&mut *loader.out.lock().unwrap_or_else(|e| e.into_inner()));
    for id in BUILTINS {
        if !compiled.contains_key(id) {
            return Err(format!("builtin module '{id}' was not compiled"));
        }
    }
    Ok(compiled)
}
