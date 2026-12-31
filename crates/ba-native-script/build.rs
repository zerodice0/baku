#[path = "src/prelude.rs"]
mod prelude;

fn main() {
    for path in [
        "build.rs",
        "src/prelude.rs",
        "../ba-commands/src/handlers/mathutils.js",
        "src/node_api.js",
        "src/timeline.js",
        "src/modifier_api.js",
        "src/mesh_edit.js",
        "src/shape/api.js",
        "src/api.js",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let runtime = psychoscript::Runtime::make().offload(false);
    let module = prelude::compile(&runtime).unwrap_or_else(|e| {
        panic!("could not compile the Baku script prelude: {}", e.message_lossy())
    });
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    std::fs::write(out.join("prelude.psbc"), module.to_bytes())
        .expect("write the compiled Baku script prelude");
    // The shared shape source probes these daemon-only features with typeof.
    let globals = module.global_identifiers()
        .filter(|name| name.starts_with("__") && !matches!(*name,
            "__appendRnaObject" | "__clearShapeKeys" | "__evalShapeFrame" | "__findRnaArmature"
            | "__liveShapeDocument" | "__newShapeInstances" | "__publishShapeImport" | "__publishShapePart"
            | "__saveShapePresentation" | "__taggedRnaObjects" | "__uniqueRnaName"
            | "__writeShapeConstraint" | "__writeShapeKeys" | "__writeShapePose" | "__writeShapeRig"))
        .collect::<Vec<_>>().join(",");
    let names = runtime.boot_modules([module])
        .globals(|_| [
            ("__call", psychoscript::HostFunction::new(|_, _| Ok(1.0.into()))),
            ("__hostItems", psychoscript::HostFunction::direct(|_, args| Ok(args.get(0)))),
            prelude::mathutils_storage_binding(),
        ])
        .execute(&format!("void [{globals}]; const stage = __bakuInit(); const {{ba,bpy,shape}} = stage; {}", prelude::API_NAMES))
        .json()
        .unwrap_or_else(|e| panic!("could not list the native API: {}", e.message_lossy()));
    std::fs::write(out.join("api-names.json"), names.to_string()).expect("write the native API names");
}
