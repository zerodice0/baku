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
    let module = prelude::compile(&psychoscript::Runtime::make()).unwrap_or_else(|e| {
        panic!("could not compile the Baku script prelude: {}", e.message_lossy())
    });
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    std::fs::write(out.join("prelude.psbc"), module.to_bytes())
        .expect("write the compiled Baku script prelude");
}
