fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("native");
    println!("cargo:rerun-if-changed={}", root.display());

    cc::Build::new()
        .include(root.join("include"))
        .file(root.join("src/sys.c"))
        .file(root.join("src/process.c"))
        .file(root.join("src/pty.c"))
        .file(root.join("src/filewatch.c"))
        .warnings(true)
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .compile("pexus_sys");
}
