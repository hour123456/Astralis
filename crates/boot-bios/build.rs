//! Build script configuring per-binary linker scripts for `x86_64-unknown-none`.

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let bios_stage_ld = manifest_dir.join("bios_stage.ld");
    let mbr_ld = manifest_dir.join("mbr.ld");

    println!("cargo:rerun-if-changed={}", bios_stage_ld.display());
    println!("cargo:rerun-if-changed={}", mbr_ld.display());

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "none" {
        println!(
            "cargo:rustc-link-arg-bin=bios_stage=-T{}",
            bios_stage_ld.display()
        );
        println!("cargo:rustc-link-arg-bin=bios_stage=--no-pie");
        println!("cargo:rustc-link-arg-bin=bios_stage=--nmagic");
        println!("cargo:rustc-link-arg-bin=bios_stage=--gc-sections");

        println!("cargo:rustc-link-arg-bin=mbr=-T{}", mbr_ld.display());
        println!("cargo:rustc-link-arg-bin=mbr=--no-pie");
        println!("cargo:rustc-link-arg-bin=mbr=--nmagic");
        println!("cargo:rustc-link-arg-bin=mbr=--gc-sections");
    }
}
