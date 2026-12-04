use std::{env, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=axplat.x");
    println!("cargo:rerun-if-changed=axplat-esp32p4.x");
    if env::var_os("CARGO_FEATURE_ARCEOS").is_some() {
        println!("cargo:rustc-link-search={}", env!("CARGO_MANIFEST_DIR"));
    }
    println!("cargo:rerun-if-env-changed=P4_HELLO_PROFILE");
    println!("cargo:rerun-if-env-changed=P4_HELLO_MAP");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("riscv32") {
        return;
    }

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("axplat.x");
    println!("cargo:rustc-link-arg-examples=-T{}", script.display());
    println!("cargo:rustc-link-arg-examples=--no-relax");
    match env::var("P4_HELLO_PROFILE").as_deref() {
        Ok("legacy") => println!("cargo:rustc-link-arg-examples=--defsym=__p4_legacy=1"),
        Ok("v3") => {}
        Err(env::VarError::NotPresent) => {}
        _ => panic!("P4_HELLO_PROFILE must be v3 or legacy"),
    }
    if let Ok(map) = env::var("P4_HELLO_MAP") {
        println!("cargo:rustc-link-arg-examples=-Map={map}");
    }
}
