use std::{env, fs, io::Result, path::PathBuf};

use quote::{format_ident, quote};

const SELECTED_PLATFORM_NAME: &str = "selected_platform.rs";
const BUILD_INFO_NAME: &str = "build_info.rs";
const PLATFORM_CRATE_ENV: &str = "AX_PLATFORM_CRATE";
const DEFAULT_PLATFORM_CRATE: &str = "axplat_dyn";
const DEFAULT_RISCV32_PLATFORM_CRATE: &str = "axplat_qemu_riscv32";

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let kernel_tls = std::env::var_os("CARGO_FEATURE_TLS").is_some()
        && std::env::var_os("CARGO_FEATURE_USPACE").is_none();
    println!("cargo::rustc-check-cfg=cfg(kernel_tls)");
    if kernel_tls {
        println!("cargo::rustc-cfg=kernel_tls");
    }

    println!("cargo:rerun-if-env-changed={PLATFORM_CRATE_ENV}");

    let config = ax_config::load_build_env()?;
    check_esp32p4_cpu_count(config.cpu_capacity)?;
    gen_selected_platform()?;
    gen_build_info(config.cpu_capacity)?;
    Ok(())
}

fn check_esp32p4_cpu_count(cpu_capacity: usize) -> Result<()> {
    let smp = env::var_os("CARGO_FEATURE_SMP").is_some();
    let explicit_count = env::var_os("SMP").is_some();
    let valid = match default_platform_crate() {
        "axplat_esp32p4" if smp => explicit_count && cpu_capacity == 2,
        "axplat_esp32p4" => !explicit_count || cpu_capacity == 1,
        DEFAULT_RISCV32_PLATFORM_CRATE => !smp,
        _ => true,
    };
    if !valid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "RV32 SMP requires the ESP32-P4 platform, an SMP feature, and --smp 2",
        ));
    }
    Ok(())
}

fn gen_selected_platform() -> Result<()> {
    let selected = default_platform_crate();
    let crate_name = env::var(PLATFORM_CRATE_ENV).unwrap_or_else(|_| selected.to_string());
    if (selected == "axplat_esp32p4") != (crate_name == "axplat_esp32p4") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ESP32-P4 requires the RV32 esp32p4 feature and matching linker script",
        ));
    }
    let content = selected_platform_source(&crate_name);
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    fs::write(out_dir.join(SELECTED_PLATFORM_NAME), content)
}

fn default_platform_crate() -> &'static str {
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("riscv32") {
        if env::var_os("CARGO_FEATURE_ESP32P4").is_some() {
            "axplat_esp32p4"
        } else {
            DEFAULT_RISCV32_PLATFORM_CRATE
        }
    } else {
        DEFAULT_PLATFORM_CRATE
    }
}

fn selected_platform_source(crate_name: &str) -> String {
    let crate_ident = format_ident!("{crate_name}");
    quote! {
        pub extern crate #crate_ident as selected;
    }
    .to_string()
}

fn gen_build_info(cpu_capacity: usize) -> Result<()> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    fs::write(
        out_dir.join(BUILD_INFO_NAME),
        build_info_source(cpu_capacity),
    )
}

fn build_info_source(cpu_capacity: usize) -> String {
    quote! {
        #[cfg(feature = "smp")]
        pub const CPU_CAPACITY: usize = #cpu_capacity;
    }
    .to_string()
}
