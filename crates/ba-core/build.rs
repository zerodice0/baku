fn main() {
    const SRC: &str = "vendor/curve_fit_nd";
    println!("cargo:rerun-if-changed={SRC}");
    let mut fitter = cc::Build::new();
    fitter
        .include(SRC)
        .warnings(false)
        .define("NDEBUG", None)
        .flag_if_supported("-std=gnu99");
    for name in ["curve_fit_cubic", "curve_fit_cubic_refit", "generic_heap"] {
        fitter.file(format!("{SRC}/intern/{name}.c"));
    }
    fitter.compile("ba_grease_pencil_curve_fit");
}
