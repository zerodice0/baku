use psychoscript::{CompiledModule, Diagnostic, HostFunction, Limits, Runtime, Val};

/// The shared mathutils prelude runs in both the standalone and daemon VM.
pub fn mathutils_storage_binding() -> (&'static str, HostFunction) {
    let storage = HostFunction::direct(|cx, args| {
        Ok(cx.small_f32_array(args.get(0)).unwrap_or_else(Val::undefined))
    });
    ("__vectorStorage", storage)
}

// List the public namespaces without traversing dynamic RNA data or a scene.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const API_NAMES: &str = r#"
const names = value => Object.keys(value).sort();
const groups = (value, exclude = []) => Object.fromEntries(names(value)
    .filter(name => !exclude.includes(name))
    .map(name => [name, typeof value[name] === "function" ? null : names(value[name])]));
return {
    globals: names(stage).filter(name => !name.startsWith("__")).concat(["fs", "params"]).sort(),
    ba: groups(ba, ["shape"]),
    shape: names(shape),
    doc: names(shape.doc),
    bpy: names(bpy),
    data: names(bpy.data),
    ops: groups(bpy.ops),
};
"#;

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
