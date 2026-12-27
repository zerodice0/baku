#[cfg(feature = "script")]
#[path = "src/native_script_ops/builtin_source.rs"]
mod builtin_source;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "script")]
    compile_script_builtins();
}

#[cfg(feature = "script")]
fn compile_script_builtins() {
    for path in [
        "src/native_script_ops/builtin_source.rs",
        "src/native_script_ops/operator_bindings.js",
        "src/native_script_ops/bpy.js",
        "src/native_script_ops/bpy",
        "src/native_script_ops/ui/runtime.js",
        "src/native_script_ops/ui/bl_ui.js",
        "src/native_script_ops/bmesh.js",
        "src/native_script_ops/shape.js",
        "src/native_script_ops/native_compat.js",
        "../ba-native-script/src/shape/api.js",
        "../ba-native-script/src/node_api.js",
        "src/handlers/mathutils.js",
        "src/handlers/bpy_extras_object_utils.js",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    for name in ["BLENDER_SYSTEM_DATAFILES", "BLENDER_SYSTEM_RESOURCES"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let boot = builtin_source::boot_modules().expect("compile Baku script boot image");
    for (name, compiled) in builtin_source::BOOTS.into_iter().zip(boot) {
        std::fs::write(out.join(format!("{name}.psbc")), compiled.to_bytes())
            .expect("write script boot module");
    }
    let operators = builtin_source::operator_module().expect("compile Baku script operators");
    std::fs::write(out.join(format!("{}.psbc", builtin_source::OPERATORS)), operators.to_bytes())
        .expect("write script operator module");
    let compat = format!("return function (bpy, api) {{\n{}\n}};",
        include_str!("src/native_script_ops/native_compat.js"));
    let compat = psychoscript::Runtime::make().compile_module(&compat, "native_compat")
        .unwrap_or_else(|error| panic!("compile native compatibility module: {}", error.message));
    std::fs::write(out.join("native_compat.psbc"), compat.to_bytes())
        .expect("write native compatibility module");
    let shape = compile_shape();
    std::fs::write(out.join("shape.psbc"), shape.to_bytes()).expect("write shape module");
    let modules = builtin_source::compile().expect("compile Baku script builtins");
    for (name, (compiled, has_tla)) in modules {
        use std::io::Write;
        let mut file = std::fs::File::create(out.join(format!("{name}.psbc")))
            .expect("create compiled script builtin");
        file.write_all(&[u8::from(has_tla)]).expect("write builtin await flag");
        file.write_all(&compiled.to_bytes()).expect("write compiled script builtin");
    }
}

#[cfg(feature = "script")]
fn compile_shape() -> psychoscript::CompiledModule {
    const ADAPTER: &str = include_str!("src/native_script_ops/shape.js");
    const SHAPES: &str = include_str!("../ba-native-script/src/shape/api.js");
    const SHADERS: &str = include_str!("../ba-native-script/src/node_api.js");
    let code = format!(
        "return function(bpy, ba, kernel) {{\n{ADAPTER}\n{SHADERS}\n{SHAPES}\n\
         __shapeInit(); return {{ api: __shapeApi, finish: __finishDeferredPresentation }};\n}};"
    );
    psychoscript::Runtime::make().compile_module(&code, "shape")
        .unwrap_or_else(|error| panic!("compile shape module: {}", error.message))
}
