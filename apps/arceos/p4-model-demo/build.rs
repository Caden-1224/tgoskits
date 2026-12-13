//! Compiles the vendored FreeRTOS demo for the P4 cumulative C ABI stage.

use std::{env, path::PathBuf, process::Command};

const C_FLAGS: &[&str] = &[
    "-march=rv32imac",
    "-mabi=ilp32",
    "-mcmodel=medany",
    "-mno-relax",
    "-ffreestanding",
    "-fno-builtin",
    "-fno-pic",
    "-fno-stack-protector",
    "-fno-asynchronous-unwind-tables",
    "-fno-unwind-tables",
    "-nostdlib",
    "-O2",
    "-g",
    "-Wall",
    "-Wextra",
    "-Wno-unused-parameter",
];

fn find_compiler() -> String {
    if let Ok(compiler) = env::var("FREERTOS_CC") {
        return compiler;
    }
    for candidate in [
        "riscv64-linux-gnu-gcc",
        "riscv32-unknown-elf-gcc",
        "riscv64-unknown-elf-gcc",
    ] {
        if Command::new(candidate)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
        {
            return candidate.to_string();
        }
    }
    panic!("no RISC-V C compiler found; set FREERTOS_CC");
}

fn main() {
    if env::var_os("CARGO_FEATURE_P4_FREERTOS").is_none() {
        return;
    }
    let target = env::var("TARGET").expect("TARGET");
    if !target.starts_with("riscv32") {
        // Host clippy/check activates features but has no C ABI symbols to link.
        return;
    }
    assert_eq!(
        target, "riscv32imac-unknown-none-elf",
        "p4-freertos is only supported on riscv32imac-unknown-none-elf"
    );

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let repo = manifest
        .ancestors()
        .nth(3)
        .expect("app lives under apps/arceos")
        .to_path_buf();
    let demo = repo.join("apps/arceos/qemu-rv32-freertos");
    let shim_include = repo.join("components/freertos-shim/include");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let compiler = find_compiler();

    let sources = [
        demo.join("demo/main_blinky.c"),
        repo.join("components/freertos-shim/port/p4/freertos_support.c"),
        demo.join("c/freertos_probe.c"),
    ];
    for source in &sources {
        let object = out.join(
            source
                .file_stem()
                .expect("source stem")
                .to_string_lossy()
                .to_string()
                + ".o",
        );
        let status = Command::new(&compiler)
            .args(C_FLAGS)
            .arg("-I")
            .arg(&shim_include)
            .arg("-I")
            .arg(demo.join("c"))
            .arg("-I")
            .arg(demo.join("demo"))
            .arg("-c")
            .arg(source)
            .arg("-o")
            .arg(&object)
            .status()
            .unwrap_or_else(|error| panic!("failed to run {compiler}: {error}"));
        assert!(status.success(), "failed to compile {}", source.display());
        println!("cargo:rustc-link-arg={}", object.display());
        println!("cargo:rerun-if-changed={}", source.display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        shim_include.join("FreeRTOS.h").display()
    );
    println!("cargo:rerun-if-changed={}", shim_include.display());
}
