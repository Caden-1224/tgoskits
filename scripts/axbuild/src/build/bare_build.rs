use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, ensure};
use clap::Args;

use crate::context::arch_spec_for_target;

#[derive(Args)]
pub(crate) struct BareExampleArgs {
    #[arg(long)]
    package: String,
    #[arg(long)]
    example: String,
    #[arg(long)]
    target: String,
    #[arg(long)]
    target_dir: PathBuf,
}

pub(crate) fn build_bare_example(args: BareExampleArgs) -> anyhow::Result<()> {
    let target = bare_build_target_for(&args.target)
        .with_context(|| format!("unsupported workspace bare target {}", args.target))?;
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.args([
        "build",
        "--locked",
        "--release",
        "--package",
        &args.package,
        "--example",
        &args.example,
    ]);
    cargo
        .args(["--target", &target.target])
        .arg("--target-dir")
        .arg(args.target_dir);
    if !target.rustflags.is_empty() {
        let key = format!("target.{:?}.rustflags={:?}", args.target, target.rustflags);
        cargo.args(["--config", &key]);
    }
    let status = cargo
        .args(target.cargo_args)
        .envs(target.env)
        .status()
        .context("starting Cargo for the bare example")?;
    ensure!(
        status.success(),
        "Cargo failed building bare example: {status}"
    );
    Ok(())
}

/// Resolved target specification, compiler defaults and build environment.
pub(crate) struct CargoBuildTarget {
    pub(crate) target: String,
    pub(crate) cargo_args: Vec<String>,
    pub(crate) rustflags: Vec<String>,
    pub(crate) env: HashMap<String, String>,
}

/// Resolves workspace-owned freestanding and custom UEFI target specifications.
pub(crate) fn bare_build_target_for(target: &str) -> Option<CargoBuildTarget> {
    if matches!(target, "loongarch64-unknown-uefi" | "riscv64-unknown-uefi") {
        return Some(CargoBuildTarget {
            target: Path::new("scripts/targets/uefi")
                .join(format!("{target}.json"))
                .display()
                .to_string(),
            cargo_args: vec![
                "-Z".to_string(),
                "json-target-spec".to_string(),
                "-Z".to_string(),
                "build-std=core,alloc".to_string(),
            ],
            // compiler_builtins otherwise embeds bitcode into object files with
            // `.llvmbc`/`.llvmcmd` sections that ELF assemblers reject.
            // The workspace release profile enables fat LTO globally; this
            // target must disable it locally because embedded bitcode is not
            // compatible with the ELF linker path.
            rustflags: vec!["-Cembed-bitcode=no".to_string(), "-Clto=off".to_string()],
            env: HashMap::from([
                (
                    "CARGO_UNSTABLE_JSON_TARGET_SPEC".to_string(),
                    "true".to_string(),
                ),
                ("CARGO_PROFILE_DEV_LTO".to_string(), "false".to_string()),
                ("CARGO_PROFILE_RELEASE_LTO".to_string(), "false".to_string()),
            ]),
        });
    }
    // The P4 boot slice shares the bare target resolver, but is not an ArceOS platform yet.
    let arch = match target {
        "riscv32imafc-unknown-none-elf" => "riscv32",
        _ => arch_spec_for_target(target)?.arch,
    };
    Some(CargoBuildTarget {
        target: Path::new("scripts/targets/bare")
            .join(format!("{target}.json"))
            .display()
            .to_string(),
        cargo_args: vec![
            "-Z".to_string(),
            "json-target-spec".to_string(),
            "-Z".to_string(),
            "build-std=core,alloc".to_string(),
        ],
        rustflags: match arch {
            // LLVM 23 otherwise limits strict-alignment memcpy lowering to
            // four stores. Keep early-boot alignment while inlining aggregates.
            "aarch64" => vec!["-Cllvm-args=--max-store-memcpy=16".to_string()],
            // The soft-float ABI cannot support the SIMD backends. Runtime
            // detection already returns false on this target; also exclude
            // their unsupported target_feature declarations from compilation.
            "x86_64" => vec!["--cfg".to_string(), "chacha20_backend=\"soft\"".to_string()],
            _ => Vec::new(),
        },
        env: HashMap::from([(
            "CARGO_UNSTABLE_JSON_TARGET_SPEC".to_string(),
            "true".to_string(),
        )]),
    })
}

/// Resolves a freestanding target while preserving external built-in targets.
pub(crate) fn freestanding_build_target_for(target: &str) -> CargoBuildTarget {
    bare_build_target_for(target).unwrap_or_else(|| CargoBuildTarget {
        target: target.to_string(),
        cargo_args: vec!["-Z".to_string(), "build-std=core,alloc".to_string()],
        rustflags: Vec::new(),
        env: HashMap::new(),
    })
}
