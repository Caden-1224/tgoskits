use std::{env, fs, path::PathBuf};

const LINKER_SCRIPT_NAME: &str = "axplat.x";

fn main() {
    println!("cargo:rerun-if-changed=axplat.x");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    println!("cargo:rustc-link-search={}", out_dir.display());
    fs::copy("axplat.x", out_dir.join(LINKER_SCRIPT_NAME)).expect("copy axplat.x to OUT_DIR");

    // The platform linker script only applies to bare-metal riscv32 links. Host
    // builds use this crate for formatting and Clippy checks.
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("riscv32") {
        println!("cargo:rustc-link-arg=-T{LINKER_SCRIPT_NAME}");
    }
}
