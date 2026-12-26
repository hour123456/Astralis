//! Build script configuring the higher-half W^X linker script and page alignment
//! for `astralis-kernel` on `x86_64-unknown-none`.

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let linker_ld = manifest_dir.join("linker.ld");

    println!("cargo:rerun-if-changed={}", linker_ld.display());

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "none" {
        println!("cargo:rustc-link-arg=-T{}", linker_ld.display());
        println!("cargo:rustc-link-arg=-z");
        println!("cargo:rustc-link-arg=max-page-size=0x1000");
        println!("cargo:rustc-link-arg=--no-pie");
        println!("cargo:rustc-link-arg=--gc-sections");
    }
}
