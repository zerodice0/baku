//! Sources and bytecode compilation shared by the build script and runtime fallback.
use psychoscript::{CompiledModule, Limits};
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

// "bl_ops" as a program imports it: the run's operator table, bound to bpy.
const BL_OPS_PROGRAM: &str = r#"import { __table_has as has, __table_call as call, __table_poll as poll } from "bpy";
import { register, install_specs, object_data_add, add_object_align_init, report_warning, warnings, drain_warnings } from "bl_ops";
function bind() { throw new Error("bl_ops.bind: the operator table is bound to this run's bpy"); }
export { bind, register, has, poll, call, install_specs, object_data_add, add_object_align_init, report_warning, warnings, drain_warnings };
"#;
pub(super) const BL_OPS_PROGRAM_ID: &str = "bl_ops.program";
pub(super) const BUILTINS: [&str; 6] = [
    "bpy", "mathutils", "bmesh", "bpy_extras.object_utils", "bl_ops", BL_OPS_PROGRAM_ID,
];

pub(super) fn source(id: &str) -> String {
    match id {
        "bpy" => BPY.to_owned(),
        "mathutils" => MATHUTILS.to_owned(),
        "bmesh" => BMESH.to_owned(),
        "bpy_extras.object_utils" => BPY_EXTRAS_OBJECT_UTILS.to_owned(),
        "bl_ops" => ba_bl_ops::js_module_source(),
        BL_OPS_PROGRAM_ID => BL_OPS_PROGRAM.to_owned(),
        _ => unreachable!("unknown builtin module"),
    }
}

pub(super) type Compiled = HashMap<&'static str, (CompiledModule, bool)>;

/// The supplied operator source captures the current install's datafile roots.
pub(super) fn compile(operators: String) -> Result<Compiled, String> {
    struct Builtins {
        operators: String,
        out: Mutex<Compiled>,
    }
    impl ModuleLoader for Builtins {
        fn load(&self, _referrer: Option<&str>, specifier: &str) -> Result<Option<LoadedModule>, String> {
            Ok(BUILTINS.contains(&specifier).then(|| LoadedModule::Source {
                id: specifier.to_owned(),
                code: if specifier == "bl_ops" { self.operators.clone() } else { source(specifier) },
                typescript: false,
            }))
        }

        fn on_compiled(&self, id: &str, module: &CompiledModule, has_tla: bool) {
            if let Some(&name) = BUILTINS.iter().find(|&&name| name == id) {
                self.out.lock().unwrap_or_else(|e| e.into_inner()).insert(name, (module.clone(), has_tla));
            }
        }
    }
    let loader = Arc::new(Builtins { operators, out: Mutex::new(HashMap::new()) });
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
