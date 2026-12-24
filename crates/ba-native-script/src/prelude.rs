use psychoscript::{CompiledModule, Diagnostic, Limits, Runtime};

pub(crate) fn compile(runtime: &Runtime) -> Result<CompiledModule, Diagnostic> {
    // Reuse the daemon's math implementation, including its Blender pole conventions.
    let math = include_str!("../../ba-commands/src/handlers/mathutils.js");
    let (body, _) = math
        .split_once("export const Vector")
        .expect("mathutils exports");
    let source = [
        "const __rna = {Vector: function(...args){ return __makeVector(...args); }};",
        body,
        "const mathutils = __MU, {Vector,Matrix,Euler,Quaternion,Color} = __MU;",
        "Matrix.prototype.mul = Matrix.prototype.matmul;",
        // The CLI wraps session and export to intercept file effects. Retain
        // the pure modeling facets when it re-groups the native mesh API.
        "let __facets;",
        "function __items(fields,...hooks){",
        "  const extra=Object.hasOwn(fields,'mesh') && __facets.get(fields.mesh);",
        "  return __hostItems(extra?Object.freeze({...extra,...fields}):fields,...hooks);",
        "}",
        "const __bakuInit = (() => {",
        include_str!("node_api.js"),
        include_str!("timeline.js"),
        include_str!("modifier_api.js"),
        include_str!("mesh_edit.js"),
        include_str!("shape/api.js"),
        include_str!("api.js"),
        "})(); return {__bakuInit};",
    ]
    .join("\n");
    // The default source limit is meant for a user's program; this one is ours.
    let limits = Limits {
        max_source_bytes: Some(1 << 20),
        ..Default::default()
    };
    runtime
        .clone()
        .limits(limits)
        .compile_module(&source, "baku-prelude.js")
}
