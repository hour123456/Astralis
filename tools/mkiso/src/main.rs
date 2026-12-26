//! Astralis OS Dual UEFI + Legacy BIOS Hybrid `.iso` & `INITRD.IMG` Builder CLI (`mkiso`).
//!
//! Usage:
//!   mkiso [OPTIONS]
//!
//! Options:
//!   --build                 Build release boot-uefi, boot-bios, and astralis-kernel (default)
//!   --skip-cargo-build      Skip invoking cargo/build_bins.sh and use supplied or prebuilt paths
//!   --kernel <PATH>         Path to KERNEL.ELF (overrides astralis-kernel build)
//!   --uefi <PATH>           Path to BOOTX64.EFI (overrides boot-uefi build)
//!   --bios-stage <PATH>     Path to bios_stage.bin (overrides boot-bios stage build)
//!   --mbr <PATH>            Path to mbr.bin (overrides boot-bios MBR build)
//!   --font <PATH>           Path to astralis_font.afnt (default: assets/astralis_font.afnt)
//!   --out <PATH>            Output ISO path (default: dist/astralis-1.0-x86_64.iso)
//!   --workspace-root <PATH> Astralis repository root (auto-detected by default)
//!   -h, --help              Show this help message

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use mkiso::iso::{build_hybrid_iso, IsoBuildConfig, IsoBuildSummary};

#[derive(Debug)]
struct CliArgs {
    build: bool,
    kernel: Option<PathBuf>,
    uefi: Option<PathBuf>,
    bios_stage: Option<PathBuf>,
    mbr: Option<PathBuf>,
    font: Option<PathBuf>,
    out: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    show_help: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            build: true,
            kernel: None,
            uefi: None,
            bios_stage: None,
            mbr: None,
            font: None,
            out: None,
            workspace_root: None,
            show_help: false,
        }
    }
}

fn print_usage() {
    println!(
        "\
Astralis OS Hybrid Dual-Boot (BIOS + UEFI) ISO & INITRD Packaging Tool (`mkiso`)

USAGE:
    mkiso [OPTIONS]

OPTIONS:
    --build                   Build release boot-uefi, boot-bios, and astralis-kernel (default)
    --skip-cargo-build        Skip running cargo builds; use provided or prebuilt artifacts
    --kernel <PATH>           Path to x86_64 KERNEL.ELF
    --uefi <PATH>             Path to BOOTX64.EFI (boot-uefi.efi)
    --bios-stage <PATH>       Path to raw bios_stage.bin (<= 32 KiB, ASTB magic @ +8)
    --mbr <PATH>              Path to raw mbr.bin (exact 512 bytes, 0x55AA @ +510)
    --font <PATH>             Path to astralis_font.afnt (default: assets/astralis_font.afnt)
    --out <PATH>              Output hybrid ISO path (default: dist/astralis-1.0-x86_64.iso)
    --workspace-root <PATH>   Path to Astralis repository root (auto-detected)
    -h, --help                Print help information"
    );
}

fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> Result<CliArgs, String> {
    let mut args = CliArgs::default();
    let mut it = iter.into_iter();
    let _bin = it.next();

    while let Some(flag) = it.next() {
        match flag.as_str() {
            "-h" | "--help" => {
                args.show_help = true;
                return Ok(args);
            }
            "--build" => args.build = true,
            "--skip-cargo-build" => args.build = false,
            "--kernel" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --kernel".to_string())?;
                args.kernel = Some(PathBuf::from(val));
            }
            "--uefi" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --uefi".to_string())?;
                args.uefi = Some(PathBuf::from(val));
            }
            "--bios-stage" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --bios-stage".to_string())?;
                args.bios_stage = Some(PathBuf::from(val));
            }
            "--mbr" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --mbr".to_string())?;
                args.mbr = Some(PathBuf::from(val));
            }
            "--font" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --font".to_string())?;
                args.font = Some(PathBuf::from(val));
            }
            "--out" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --out".to_string())?;
                args.out = Some(PathBuf::from(val));
            }
            "--workspace-root" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value after --workspace-root".to_string())?;
                args.workspace_root = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument '{other}' (pass --help for usage)"));
            }
        }
    }

    Ok(args)
}

fn detect_workspace_root(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(root) = explicit {
        return Ok(root.to_path_buf());
    }

    let is_astralis_root = |p: &Path| {
        p.join("Cargo.toml").is_file()
            && p.join("crates/boot-uefi/Cargo.toml").is_file()
            && p.join("crates/boot-bios/build_bins.sh").is_file()
    };

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            if is_astralis_root(ancestor) {
                return Ok(ancestor.to_path_buf());
            }
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for ancestor in manifest_dir.ancestors() {
        if is_astralis_root(ancestor) {
            return Ok(ancestor.to_path_buf());
        }
    }

    Err("could not auto-detect Astralis workspace root (pass --workspace-root <PATH>)".to_string())
}

fn run_checked_command(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd
        .status()
        .map_err(|e| format!("failed to spawn {label}: {e}"))?;
    if !status.success() {
        return Err(format!("{label} failed with exit status {status}"));
    }
    Ok(())
}

fn build_uefi_bootloader(workspace_root: &Path, shared_target_dir: Option<&Path>) -> Result<PathBuf, String> {
    println!("[mkiso] Building boot-uefi (x86_64-unknown-uefi, --release)...");
    let manifest = workspace_root.join("crates/boot-uefi/Cargo.toml");
    let target_dir = shared_target_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| workspace_root.join("crates/boot-uefi/target"));

    let mut cmd = Command::new("cargo");
    cmd.env("CARGO_TARGET_DIR", &target_dir).args([
        "build",
        "--manifest-path",
        manifest.to_str().ok_or("non-UTF-8 manifest path")?,
        "--target",
        "x86_64-unknown-uefi",
        "--release",
    ]);
    run_checked_command(&mut cmd, "cargo build boot-uefi")?;

    Ok(target_dir.join("x86_64-unknown-uefi/release/boot-uefi.efi"))
}

fn build_bios_bootloaders(
    workspace_root: &Path,
    shared_target_dir: Option<&Path>,
) -> Result<(PathBuf, PathBuf), String> {
    println!("[mkiso] Building boot-bios (mbr.bin + bios_stage.bin, --release)...");
    let script = workspace_root.join("crates/boot-bios/build_bins.sh");
    let target_dir = shared_target_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| workspace_root.join("crates/boot-bios/target"));
    let out_dir = target_dir.join("boot-bios-bins");

    let mut cmd = Command::new("bash");
    cmd.env("CARGO_TARGET_DIR", &target_dir)
        .arg(&script)
        .arg(&out_dir);
    run_checked_command(&mut cmd, "crates/boot-bios/build_bins.sh")?;

    Ok((out_dir.join("mbr.bin"), out_dir.join("bios_stage.bin")))
}

fn build_kernel_elf(workspace_root: &Path, shared_target_dir: Option<&Path>) -> Result<PathBuf, String> {
    println!("[mkiso] Building astralis-kernel (x86_64-unknown-none, --release)...");
    let manifest = workspace_root.join("crates/astralis-kernel/Cargo.toml");
    let target_dir = shared_target_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| workspace_root.join("crates/astralis-kernel/target"));

    let mut cmd = Command::new("cargo");
    cmd.env("CARGO_TARGET_DIR", &target_dir).args([
        "build",
        "--manifest-path",
        manifest.to_str().ok_or("non-UTF-8 manifest path")?,
        "--target",
        "x86_64-unknown-none",
        "--release",
    ]);
    run_checked_command(&mut cmd, "cargo build astralis-kernel")?;

    Ok(target_dir.join("x86_64-unknown-none/release/astralis-kernel"))
}

fn print_summary(summary: &IsoBuildSummary) {
    let iso_mib = (summary.iso_size_bytes as f64) / (1024.0 * 1024.0);
    let esp_mib = (summary.esp_size_bytes as f64) / (1024.0 * 1024.0);
    let loc = &summary.locations;
    let astb = &loc.astb_header;

    println!();
    println!("========================================================================");
    println!("  Astralis OS Hybrid Dual-Boot ISO Built Successfully");
    println!("========================================================================");
    println!("  Output ISO     : {}", summary.out_iso_path.display());
    println!(
        "  ISO Size       : {} bytes ({:.2} MiB)",
        summary.iso_size_bytes, iso_mib
    );
    println!("  ISO SHA-256    : {}", summary.iso_sha256_hex);
    println!("------------------------------------------------------------------------");
    println!(
        "  BIOS El Torito : /BOOT/BIOS/BIOS_ISO.BIN @ LBA {} (offset {:#010x}, {} B, load-size {}x512B)",
        loc.bios_iso.lba,
        loc.bios_iso.byte_offset(),
        summary.bios_iso_size_bytes,
        summary.bios_load_size_512
    );
    println!(
        "  ASTB Patched   : magic=ASTB v{} sector={}B mode={} active={} pending={:#04x} attempts={}",
        astb.version,
        astb.sector_size,
        astb.boot_mode,
        astb.active_slot,
        astb.pending_slot,
        astb.boot_attempts
    );
    println!(
        "  UEFI El Torito : /BOOT/EFI/EFIBOOT.IMG   @ LBA {} (offset {:#010x}, {:.2} MiB, {} FAT32 clusters)",
        loc.efiboot_img.lba,
        loc.efiboot_img.byte_offset(),
        esp_mib,
        summary.esp_bpb.cluster_count()
    );
    println!(
        "  KERNEL.ELF     : /ASTRALIS/KERNEL.ELF    @ LBA {} (offset {:#010x}, {} bytes)",
        loc.kernel_elf.lba,
        loc.kernel_elf.byte_offset(),
        loc.kernel_elf.size
    );
    println!(
        "  INITRD.IMG     : /ASTRALIS/INITRD.IMG    @ LBA {} (offset {:#010x}, {} bytes, {} files)",
        loc.initrd_img.lba,
        loc.initrd_img.byte_offset(),
        summary.initrd_size_bytes,
        summary.initrd_entries.len()
    );
    for (name, size) in &summary.initrd_entries {
        println!("                   - {name:<28} ({size} bytes)");
    }
    println!(
        "  Signed Update  : v1.0.1 .aupd ({} bytes, sha256={}...)",
        summary.update_bundle_size_bytes,
        &summary.update_bundle_sha256_hex[..16]
    );
    println!("========================================================================");
}

fn run() -> Result<(), String> {
    let args = parse_args(env::args())?;
    if args.show_help {
        print_usage();
        return Ok(());
    }

    let workspace_root = detect_workspace_root(args.workspace_root.as_deref())?;
    let shared_target_dir = env::var_os("CARGO_TARGET_DIR").map(PathBuf::from);

    let uefi_efi_path = match args.uefi {
        Some(p) => p,
        None if args.build => build_uefi_bootloader(&workspace_root, shared_target_dir.as_deref())?,
        None => {
            let base = shared_target_dir
                .as_deref()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| workspace_root.join("crates/boot-uefi/target"));
            base.join("x86_64-unknown-uefi/release/boot-uefi.efi")
        }
    };

    let (mbr_bin_path, bios_stage_path) = match (args.mbr, args.bios_stage) {
        (Some(m), Some(s)) => (m, s),
        (opt_m, opt_s) if args.build => {
            let (built_m, built_s) =
                build_bios_bootloaders(&workspace_root, shared_target_dir.as_deref())?;
            (opt_m.unwrap_or(built_m), opt_s.unwrap_or(built_s))
        }
        (opt_m, opt_s) => {
            let base = shared_target_dir
                .as_deref()
                .map(|t| t.join("boot-bios-bins"))
                .unwrap_or_else(|| workspace_root.join("crates/boot-bios/target/x86_64-unknown-none/release"));
            (
                opt_m.unwrap_or_else(|| base.join("mbr.bin")),
                opt_s.unwrap_or_else(|| base.join("bios_stage.bin")),
            )
        }
    };

    let kernel_elf_path = match args.kernel {
        Some(p) => p,
        None if args.build => build_kernel_elf(&workspace_root, shared_target_dir.as_deref())?,
        None => {
            let base = shared_target_dir
                .as_deref()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| workspace_root.join("crates/astralis-kernel/target"));
            base.join("x86_64-unknown-none/release/astralis-kernel")
        }
    };

    let font_afnt_path = args
        .font
        .unwrap_or_else(|| workspace_root.join("assets/astralis_font.afnt"));
    let out_iso_path = args
        .out
        .unwrap_or_else(|| workspace_root.join("dist/astralis-1.0-x86_64.iso"));

    let summary = build_hybrid_iso(&IsoBuildConfig {
        uefi_efi_path,
        mbr_bin_path,
        bios_stage_path,
        kernel_elf_path,
        font_afnt_path,
        out_iso_path,
    })?;

    print_summary(&summary);
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mkiso error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_defaults_and_custom_overrides() {
        let defaults = parse_args(["mkiso".to_string()]).expect("default args should parse");
        assert!(defaults.build);
        assert!(!defaults.show_help);
        assert!(defaults.kernel.is_none());
        assert!(defaults.out.is_none());

        let custom = parse_args([
            "mkiso".to_string(),
            "--skip-cargo-build".to_string(),
            "--kernel".to_string(),
            "/tmp/k.elf".to_string(),
            "--uefi".to_string(),
            "/tmp/bootx64.efi".to_string(),
            "--bios-stage".to_string(),
            "/tmp/bios_stage.bin".to_string(),
            "--mbr".to_string(),
            "/tmp/mbr.bin".to_string(),
            "--font".to_string(),
            "/tmp/font.afnt".to_string(),
            "--out".to_string(),
            "/tmp/out.iso".to_string(),
        ])
        .expect("custom args should parse");

        assert!(!custom.build);
        assert_eq!(custom.kernel, Some(PathBuf::from("/tmp/k.elf")));
        assert_eq!(custom.uefi, Some(PathBuf::from("/tmp/bootx64.efi")));
        assert_eq!(custom.bios_stage, Some(PathBuf::from("/tmp/bios_stage.bin")));
        assert_eq!(custom.mbr, Some(PathBuf::from("/tmp/mbr.bin")));
        assert_eq!(custom.font, Some(PathBuf::from("/tmp/font.afnt")));
        assert_eq!(custom.out, Some(PathBuf::from("/tmp/out.iso")));
    }

    #[test]
    fn cli_rejects_unknown_and_missing_value_flags() {
        assert!(parse_args(["mkiso".to_string(), "--bogus".to_string()]).is_err());
        assert!(parse_args(["mkiso".to_string(), "--kernel".to_string()]).is_err());
        let help = parse_args(["mkiso".to_string(), "--help".to_string()]).unwrap();
        assert!(help.show_help);
    }
}
