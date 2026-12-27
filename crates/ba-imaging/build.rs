fn main() {
    println!("cargo:rerun-if-changed=src/nanosvg.c");
    println!("cargo:rerun-if-changed=src/nanosvg.h");
    cc::Build::new().file("src/nanosvg.c").compile("ba_nanosvg");
}
