use std::path::{Path, PathBuf};

fn main() {
    embuild::espidf::sysenv::output();
    let compiler = find_compiler();
    compile_assembly(&compiler, "src/idct_pie.S", "dvd_p4_idct_pie");
    compile_assembly(&compiler, "src/motion_pie.S", "dvd_p4_motion_pie");
    // The CDC FIFO also needs this symbol in builds with no video decoder.
    println!("cargo:rustc-link-arg=-Wl,--undefined=dvd_p4_pie_copy_bytes");
}

fn find_compiler() -> PathBuf {
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo supplies CARGO_MANIFEST_DIR"),
    );
    let toolchains = manifest_dir.join(".embuild/espressif/tools/riscv32-esp-elf");
    std::fs::read_dir(toolchains)
        .expect("ESP-IDF RISC-V GCC toolchain is installed in the workspace")
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("riscv32-esp-elf/bin/riscv32-esp-elf-gcc"))
        .find(|path| path.is_file())
        .expect("ESP-IDF RISC-V GCC executable is installed in the workspace")
}

fn compile_assembly(compiler: &Path, source: &str, library: &str) {
    let binary_dir = compiler
        .parent()
        .expect("ESP-IDF GCC executable has a parent directory");
    cc::Build::new()
        .compiler(compiler)
        .archiver(binary_dir.join("riscv32-esp-elf-ar"))
        .ranlib(binary_dir.join("riscv32-esp-elf-ranlib"))
        .file(source)
        .flag("-march=rv32imafc_xespv")
        .flag("-mabi=ilp32f")
        .compile(library);
    println!("cargo:rerun-if-changed={source}");
}
