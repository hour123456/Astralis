//! Dark-glass Aero Shell Terminal (`TerminalApp` — 터미널 / Astralis Shell).
//!
//! Features scrolling dark-glass output buffer, command prompt `astralis:/$`,
//! Up/Down command history, Korean 2-Beolsik / English input via `HangulIme`,
//! and real execution of all built-in Astralis OS shell commands against live
//! `Vfs`, `HardwareInventory`, `TaskInfo`, `dmesg`, and `UpdateStatus`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use aero_wm::{draw_aero_badge, tr, Canvas, HangulIme, ImeMode, Rect, TextKey};
use astralis_abi::{AeroThemeColor, InputEvent, KeyCode, Language, UpdateStatus};
use astralis_font::FontRenderer;
use astralis_fs::{normalize_path, FileSystem};

use crate::util::{format_bytes, format_ipv4, format_mac, format_slot_label, parse_ipv4};
use crate::{AppAction, AppContext};

const MAX_SCROLLBACK_LINES: usize = 500;
const LINE_HEIGHT: u32 = 18;
const FONT_SIZE: u16 = 13;

#[derive(Debug, Clone)]
struct OutputLine {
    text: String,
    color: u32,
}

/// Dark-glass Aero Terminal & Astralis OS Shell.
#[derive(Debug, Clone)]
pub struct TerminalApp {
    cwd: String,
    lines: Vec<OutputLine>,
    input: String,
    history: Vec<String>,
    history_idx: Option<usize>,
    scroll_from_bottom: usize,
    ime: HangulIme,
    welcomed: bool,
    prev_left: bool,
}

impl Default for TerminalApp {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalApp {
    pub fn new() -> Self {
        Self {
            cwd: String::from("/"),
            lines: Vec::new(),
            input: String::new(),
            history: Vec::new(),
            history_idx: None,
            scroll_from_bottom: 0,
            ime: HangulIme::with_mode(ImeMode::English),
            welcomed: false,
            prev_left: false,
        }
    }

    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    pub fn input_text(&self) -> &str {
        &self.input
    }

    pub const fn ime_mode(&self) -> ImeMode {
        self.ime.mode()
    }

    /// Returns all plain output lines currently in the scrollback buffer.
    pub fn output_lines(&self) -> Vec<&str> {
        self.lines.iter().map(|l| l.text.as_str()).collect()
    }

    /// Appends arbitrary text (splitting on `\n`) to the terminal output buffer.
    /// Useful for asynchronous kernel responses such as `ping` ICMP replies!
    pub fn push_output(&mut self, text: &str) {
        self.push_colored(text, 0xFFE2_ECF6);
    }

    fn push_colored(&mut self, text: &str, color: u32) {
        for part in text.split('\n') {
            self.lines.push(OutputLine {
                text: part.to_string(),
                color,
            });
        }
        if self.lines.len() > MAX_SCROLLBACK_LINES {
            let excess = self.lines.len() - MAX_SCROLLBACK_LINES;
            self.lines.drain(0..excess);
        }
        self.scroll_from_bottom = 0;
    }

    fn ensure_welcome(&mut self, lang: Language) {
        if !self.welcomed {
            self.welcomed = true;
            self.push_colored(tr(lang, TextKey::TerminalWelcome), 0xFF7C_D4FF);
        }
    }

    fn prompt_prefix(&self) -> String {
        format!("astralis:{}$ ", self.cwd)
    }

    fn resolve_path(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "~" {
            return String::from("/");
        }
        let combined = if trimmed.starts_with('/') {
            trimmed.to_string()
        } else if self.cwd == "/" {
            format!("/{}", trimmed)
        } else {
            format!("{}/{}", self.cwd, trimmed)
        };
        normalize_path(&combined).unwrap_or_else(|_| String::from("/"))
    }

    /// Executes a shell command line immediately against `ctx` and appends output to the console.
    pub fn execute_line(&mut self, raw_line: &str, ctx: &mut AppContext<'_>) -> AppAction {
        self.ensure_welcome(ctx.language);
        let line = raw_line.trim();
        let prompt_echo = format!("{}{}", self.prompt_prefix(), line);
        self.push_colored(&prompt_echo, 0xFF8C_E8B8);

        if line.is_empty() {
            return AppAction::None;
        }
        if self.history.last().map(|s| s.as_str()) != Some(line) {
            self.history.push(line.to_string());
        }
        self.history_idx = None;

        // Split first command word and remainder
        let mut split_iter = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let cmd = split_iter.next().unwrap_or("");
        let rest = split_iter.next().unwrap_or("").trim_start();
        let args: Vec<&str> = rest.split_whitespace().collect();

        match cmd {
            "help" => {
                let text = match ctx.language {
                    Language::Korean => concat!(
                        "Astralis Shell 기본 명령어:\n",
                        "  파일시스템: pwd, ls [경로], cd <경로>, cat <경로>, mkdir <경로>, touch <경로>, write <경로> <내용>, rm <경로>\n",
                        "  시스템/HW : uname [-a], date, ps, mem, lscpu, lspci, lsblk, dmesg, ifconfig, ping <IP>\n",
                        "  설정/제어 : update status|check|apply, lang ko|en, theme sky|frost|aurora|graphite|emerald|ruby\n",
                        "  전원/기타 : echo <문자열>, clear, reboot, shutdown"
                    ),
                    Language::English => concat!(
                        "Astralis Shell Built-in Commands:\n",
                        "  Filesystem: pwd, ls [path], cd <path>, cat <path>, mkdir <path>, touch <path>, write <path> <text>, rm <path>\n",
                        "  System/HW : uname [-a], date, ps, mem, lscpu, lspci, lsblk, dmesg, ifconfig, ping <IP>\n",
                        "  Settings  : update status|check|apply, lang ko|en, theme sky|frost|aurora|graphite|emerald|ruby\n",
                        "  Power/Misc: echo <text>, clear, reboot, shutdown"
                    ),
                };
                self.push_colored(text, 0xFFBC_E0FF);
                AppAction::None
            }
            "clear" => {
                self.lines.clear();
                self.scroll_from_bottom = 0;
                AppAction::None
            }
            "echo" => {
                self.push_output(rest);
                AppAction::None
            }
            "pwd" => {
                let cur = self.cwd.clone();
                self.push_output(&cur);
                AppAction::None
            }
            "ls" => {
                let target = if let Some(&p) = args.first() {
                    self.resolve_path(p)
                } else {
                    self.cwd.clone()
                };
                match ctx.vfs.read_dir(&target) {
                    Ok(mut entries) => {
                        entries.sort_by(|a, b| {
                            b.is_dir
                                .cmp(&a.is_dir)
                                .then_with(|| a.name.cmp(&b.name))
                        });
                        if entries.is_empty() {
                            self.push_colored("(empty)", 0xFF8C_9EB2);
                        } else {
                            for e in entries {
                                if e.is_dir {
                                    self.push_colored(&format!("  <DIR>  {}/", e.name), 0xFF7C_D4FF);
                                } else {
                                    self.push_output(&format!(
                                        "  {:>8}  {}",
                                        format_bytes(e.size),
                                        e.name
                                    ));
                                }
                            }
                        }
                    }
                    Err(err) => self.push_colored(&format!("ls: {}: {}", target, err), 0xFFFF_7A7A),
                }
                AppAction::None
            }
            "cd" => {
                let target = if let Some(&p) = args.first() {
                    self.resolve_path(p)
                } else {
                    String::from("/")
                };
                match ctx.vfs.stat(&target) {
                    Ok(entry) if entry.is_dir => {
                        self.cwd = target;
                    }
                    Ok(_) => {
                        self.push_colored(&format!("cd: not a directory: {}", target), 0xFFFF_7A7A);
                    }
                    Err(err) => {
                        self.push_colored(&format!("cd: {}: {}", target, err), 0xFFFF_7A7A);
                    }
                }
                AppAction::None
            }
            "cat" => {
                let Some(&p) = args.first() else {
                    self.push_colored("usage: cat <path>", 0xFFFF_C866);
                    return AppAction::None;
                };
                let target = self.resolve_path(p);
                match ctx.vfs.read_file(&target) {
                    Ok(bytes) => {
                        let s = String::from_utf8_lossy(&bytes);
                        self.push_output(&s);
                    }
                    Err(err) => self.push_colored(&format!("cat: {}: {}", target, err), 0xFFFF_7A7A),
                }
                AppAction::None
            }
            "mkdir" => {
                let Some(&p) = args.first() else {
                    self.push_colored("usage: mkdir <path>", 0xFFFF_C866);
                    return AppAction::None;
                };
                let target = self.resolve_path(p);
                match ctx.vfs.create_dir_all(&target) {
                    Ok(()) => self.push_colored(&format!("created {}", target), 0xFF7E_E89C),
                    Err(err) => self.push_colored(&format!("mkdir: {}: {}", target, err), 0xFFFF_7A7A),
                }
                AppAction::None
            }
            "touch" => {
                let Some(&p) = args.first() else {
                    self.push_colored("usage: touch <path>", 0xFFFF_C866);
                    return AppAction::None;
                };
                let target = self.resolve_path(p);
                if ctx.vfs.exists(&target) {
                    self.push_output(&format!("ok {}", target));
                } else {
                    match ctx.vfs.write_file(&target, b"") {
                        Ok(()) => self.push_colored(&format!("created {}", target), 0xFF7E_E89C),
                        Err(err) => {
                            self.push_colored(&format!("touch: {}: {}", target, err), 0xFFFF_7A7A)
                        }
                    }
                }
                AppAction::None
            }
            "write" => {
                let mut parts = rest.splitn(2, |c: char| c.is_ascii_whitespace());
                let Some(path_arg) = parts.next().filter(|s| !s.is_empty()) else {
                    self.push_colored("usage: write <path> <text...>", 0xFFFF_C866);
                    return AppAction::None;
                };
                let body = parts.next().unwrap_or("").trim_start();
                let target = self.resolve_path(path_arg);
                match ctx.vfs.write_file(&target, body.as_bytes()) {
                    Ok(()) => self.push_colored(
                        &format!("wrote {} bytes to {}", body.len(), target),
                        0xFF7E_E89C,
                    ),
                    Err(err) => self.push_colored(&format!("write: {}: {}", target, err), 0xFFFF_7A7A),
                }
                AppAction::None
            }
            "rm" => {
                let Some(&p) = args.first() else {
                    self.push_colored("usage: rm <path>", 0xFFFF_C866);
                    return AppAction::None;
                };
                let target = self.resolve_path(p);
                match ctx.vfs.remove(&target) {
                    Ok(()) => self.push_colored(&format!("removed {}", target), 0xFF7E_E89C),
                    Err(err) => self.push_colored(&format!("rm: {}: {}", target, err), 0xFFFF_7A7A),
                }
                AppAction::None
            }
            "uname" => {
                if args.contains(&"-a") {
                    self.push_output(&format!(
                        "Astralis OS {} x86_64 {} {} Pure-Rust-Aero",
                        ctx.os_version,
                        ctx.firmware.as_str(),
                        format_slot_label(ctx.active_slot),
                    ));
                } else {
                    self.push_output(&format!("Astralis OS {} x86_64", ctx.os_version));
                }
                AppAction::None
            }
            "date" => {
                self.push_output(&format!(
                    "{} ({})",
                    ctx.time.format_iso(),
                    ctx.time.format_date(ctx.language)
                ));
                AppAction::None
            }
            "ps" => {
                self.push_colored("  PID   TID  STATE       CORE  MEM(KB)  NAME", 0xFF7C_D4FF);
                for t in ctx.tasks {
                    self.push_output(&format!(
                        "  {:>3}  {:>4}  {:<10}  {:>4}  {:>7}  {}",
                        t.pid.as_u64(),
                        t.tid.as_u64(),
                        t.state.as_str(),
                        t.core_id,
                        t.memory_kb,
                        t.name
                    ));
                }
                AppAction::None
            }
            "mem" => {
                let m = &ctx.hw.memory_stats;
                self.push_colored("Physical Memory & Kernel Heap:", 0xFF7C_D4FF);
                self.push_output(&format!(
                    "  Total : {}  Usable: {}",
                    format_bytes(m.total_bytes),
                    format_bytes(m.usable_bytes)
                ));
                self.push_output(&format!(
                    "  Used  : {}  Free  : {}",
                    format_bytes(m.used_bytes),
                    format_bytes(m.free_bytes)
                ));
                self.push_output(&format!(
                    "  Heap  : {} / {}",
                    format_bytes(m.kernel_heap_used),
                    format_bytes(m.kernel_heap_total)
                ));
                if !ctx.hw.dimms.is_empty() {
                    self.push_colored("SMBIOS DDR DIMMs:", 0xFF7C_D4FF);
                    for d in &ctx.hw.dimms {
                        self.push_output(&format!(
                            "  {} : {} {} MiB @ {} MT/s ({} {})",
                            d.slot_locator,
                            d.memory_type,
                            d.size_mib,
                            d.speed_mts,
                            d.manufacturer,
                            d.part_number
                        ));
                    }
                }
                AppAction::None
            }
            "lscpu" => {
                let c = &ctx.hw.cpu;
                self.push_colored("CPU Information (x86_64):", 0xFF7C_D4FF);
                self.push_output(&format!("  Vendor   : {}", c.vendor));
                self.push_output(&format!("  Brand    : {}", c.brand));
                self.push_output(&format!(
                    "  ID       : Family {} Model {} Stepping {}",
                    c.family, c.model, c.stepping
                ));
                self.push_output(&format!(
                    "  Cores    : {} physical / {} logical",
                    c.physical_cores, c.logical_cores
                ));
                self.push_output(&format!(
                    "  Clock    : Base {} MHz / TSC {} MHz",
                    c.base_freq_mhz, c.tsc_freq_mhz
                ));
                let mut flags = Vec::new();
                if c.has_sse42 {
                    flags.push("SSE4.2");
                }
                if c.has_avx {
                    flags.push("AVX");
                }
                if c.has_avx2 {
                    flags.push("AVX2");
                }
                if c.has_aes_ni {
                    flags.push("AES-NI");
                }
                if c.has_x2apic {
                    flags.push("x2APIC");
                }
                if c.has_pat {
                    flags.push("PAT");
                }
                if c.has_smep {
                    flags.push("SMEP");
                }
                if c.has_nx {
                    flags.push("NX");
                }
                self.push_output(&format!("  Flags    : {}", flags.join(" ")));
                if let Some(temp) = c.temperature_celsius {
                    self.push_output(&format!("  Temp     : {} C", temp));
                }
                AppAction::None
            }
            "lspci" => {
                if ctx.hw.pci_devices.is_empty() {
                    self.push_colored("(no PCIe devices enumerated)", 0xFF8C_9EB2);
                } else {
                    for p in &ctx.hw.pci_devices {
                        let drv = p.driver_bound.as_deref().unwrap_or("-");
                        self.push_output(&format!(
                            "  {:02x}:{:02x}.{} [{:02x}{:02x}] {:04x}:{:04x} {} (irq={}, drv={})",
                            p.bus,
                            p.device,
                            p.function,
                            p.class_code,
                            p.subclass,
                            p.vendor_id,
                            p.device_id,
                            p.description,
                            p.irq_line,
                            drv
                        ));
                    }
                }
                AppAction::None
            }
            "lsblk" => {
                if ctx.hw.storage_devices.is_empty() {
                    self.push_colored("(no storage block devices detected)", 0xFF8C_9EB2);
                } else {
                    self.push_colored("  NAME    BUS            SIZE        TYPE  MODEL", 0xFF7C_D4FF);
                    for s in &ctx.hw.storage_devices {
                        let kind = if s.read_only {
                            "RO"
                        } else if s.is_ssd {
                            "SSD"
                        } else {
                            "HDD"
                        };
                        self.push_output(&format!(
                            "  {:<6}  {:<13}  {:>10}  {:<4}  {} ({})",
                            s.name,
                            s.bus.as_str(),
                            format_bytes(s.capacity_bytes()),
                            kind,
                            s.model,
                            s.link_speed
                        ));
                    }
                }
                AppAction::None
            }
            "dmesg" => {
                if ctx.dmesg.is_empty() {
                    self.push_colored("(kernel log ring buffer is empty)", 0xFF8C_9EB2);
                } else {
                    for entry in ctx.dmesg {
                        self.push_output(entry);
                    }
                }
                AppAction::None
            }
            "ifconfig" => {
                if ctx.hw.net_devices.is_empty() {
                    self.push_colored("(no network adapters detected)", 0xFF8C_9EB2);
                } else {
                    for nic in &ctx.hw.net_devices {
                        let state = if nic.link_up { "UP" } else { "DOWN" };
                        self.push_colored(
                            &format!(
                                "{}: <{}> speed={}Mbps driver={}",
                                nic.name, state, nic.speed_mbps, nic.driver_name
                            ),
                            0xFF7C_D4FF,
                        );
                        let ip = nic
                            .ipv4_addr
                            .map(format_ipv4)
                            .unwrap_or_else(|| String::from("0.0.0.0"));
                        let mask = nic
                            .subnet_mask
                            .map(format_ipv4)
                            .unwrap_or_else(|| String::from("0.0.0.0"));
                        let gw = nic
                            .gateway
                            .map(format_ipv4)
                            .unwrap_or_else(|| String::from("-"));
                        self.push_output(&format!(
                            "  ether {}  inet {}  netmask {}  gw {}",
                            format_mac(nic.mac),
                            ip,
                            mask,
                            gw
                        ));
                        self.push_output(&format!(
                            "  RX packets: {}  TX packets: {}",
                            nic.rx_packets, nic.tx_packets
                        ));
                    }
                }
                AppAction::None
            }
            "ping" => {
                let Some(&host) = args.first() else {
                    self.push_colored("usage: ping <a.b.c.d>", 0xFFFF_C866);
                    return AppAction::None;
                };
                match parse_ipv4(host) {
                    Some(ip) => {
                        self.push_colored(
                            &format!("PING {}: sending ICMP echo request...", format_ipv4(ip)),
                            0xFF7E_E89C,
                        );
                        AppAction::PingHost(ip)
                    }
                    None => {
                        self.push_colored(&format!("ping: invalid IPv4 address '{}'", host), 0xFFFF_7A7A);
                        AppAction::None
                    }
                }
            }
            "update" => match args.first().copied().unwrap_or("status") {
                "status" => {
                    self.push_colored(
                        &format!(
                            "Astralis Updater — OS {} | {} | {}",
                            ctx.os_version,
                            ctx.firmware.as_str(),
                            format_slot_label(ctx.active_slot)
                        ),
                        0xFF7C_D4FF,
                    );
                    self.push_output(&format!("  Status: {}", describe_update_status(ctx.update_status)));
                    AppAction::None
                }
                "check" => {
                    self.push_colored("Checking for signed Ed25519 Astralis updates...", 0xFF7E_E89C);
                    AppAction::CheckForUpdates
                }
                "apply" => {
                    let offline_path = args.get(1).map(|s| {
                        if *s == "offline" || *s == "local" {
                            String::from("/updates/astralis-1.0.1.aupd")
                        } else {
                            self.resolve_path(s)
                        }
                    });
                    self.push_colored("Applying verified A/B update package...", 0xFF7E_E89C);
                    AppAction::ApplyUpdate { offline_path }
                }
                other => {
                    self.push_colored(
                        &format!("update: unknown subcommand '{}' (use status|check|apply)", other),
                        0xFFFF_7A7A,
                    );
                    AppAction::None
                }
            },
            "lang" => {
                let Some(&code) = args.first() else {
                    self.push_output(&format!(
                        "current language: {} ({})",
                        ctx.language.display_name(),
                        ctx.language.code()
                    ));
                    return AppAction::None;
                };
                match Language::from_code(code) {
                    Some(lang) => {
                        self.push_colored(
                            &format!("Language -> {} ({})", lang.display_name(), lang.code()),
                            0xFF7E_E89C,
                        );
                        AppAction::SetLanguage(lang)
                    }
                    None => {
                        self.push_colored("usage: lang ko|en", 0xFFFF_C866);
                        AppAction::None
                    }
                }
            }
            "theme" => {
                let Some(&name) = args.first() else {
                    self.push_colored(
                        "usage: theme sky|frost|aurora|graphite|emerald|ruby",
                        0xFFFF_C866,
                    );
                    return AppAction::None;
                };
                match parse_theme(name) {
                    Some(theme) => {
                        self.push_colored(
                            &format!("Aero Glass theme -> {}", theme.name(ctx.language)),
                            0xFF7E_E89C,
                        );
                        AppAction::SetTheme(theme)
                    }
                    None => {
                        self.push_colored(
                            "unknown theme (use sky|frost|aurora|graphite|emerald|ruby)",
                            0xFFFF_7A7A,
                        );
                        AppAction::None
                    }
                }
            }
            "reboot" => {
                self.push_colored("System rebooting...", 0xFFFF_C866);
                AppAction::Reboot
            }
            "shutdown" => {
                self.push_colored("System shutting down...", 0xFFFF_C866);
                AppAction::Shutdown
            }
            unknown => {
                self.push_colored(
                    &format!("ash: command not found: {} (type 'help')", unknown),
                    0xFFFF_7A7A,
                );
                AppAction::None
            }
        }
    }

    fn compute_layout(rect: Rect) -> TerminalLayout {
        let header_h = 24u32.min(rect.h);
        let header = Rect::new(rect.x, rect.y, rect.w, header_h);
        let ime_badge = Rect::new(header.right() - 52, header.y + 3, 44, 18);
        let body = Rect::new(
            rect.x,
            header.bottom(),
            rect.w,
            rect.h.saturating_sub(header_h),
        );
        TerminalLayout {
            header,
            ime_badge,
            body,
        }
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        font: &FontRenderer<'_>,
        ctx: &mut AppContext<'_>,
        focused: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        self.ensure_welcome(ctx.language);
        let layout = Self::compute_layout(rect);

        // Dark-glass Aero console surface
        canvas.fill_gradient_v(rect, 0xEC0C_1828, 0xF408_101C);
        // Subtle glossy diagonal top reflection band
        canvas.fill_gradient_v(
            Rect::new(rect.x, rect.y, rect.w, (rect.h / 5).min(64)),
            0x1EFF_FFFF,
            0x00FF_FFFF,
        );
        canvas.stroke_rect(rect, 0x5066_A8E0);

        // Top translucent status strip inside console
        canvas.fill_rect_alpha(layout.header, 0x6014_263E);
        canvas.fill_rect_alpha(
            Rect::new(layout.header.x, layout.header.bottom() - 1, layout.header.w, 1),
            0x446C_B0E8,
        );
        let header_title = format!(
            "{}  —  {}  [{}]",
            tr(ctx.language, TextKey::AppTerminalTitle),
            self.cwd,
            format_slot_label(ctx.active_slot)
        );
        canvas.draw_text_clipped(
            font,
            12,
            Rect::from_ltrb(layout.header.x + 8, layout.header.y, layout.ime_badge.x - 8, layout.header.bottom()),
            layout.header.x + 8,
            layout.header.y + 5,
            &header_title,
            0xFF9E_C8EA,
        );

        let (ime_lbl, ime_bg) = match self.ime.mode() {
            ImeMode::Hangul => ("한", 0xFF1F_7AD0),
            ImeMode::English => ("EN", 0xFF3E_5268),
        };
        draw_aero_badge(canvas, layout.ime_badge, ime_lbl, ime_bg, 0xFFFF_FFFF, font);

        // Output lines + active prompt line
        let inner = layout.body.inset(10, 6);
        if inner.is_empty() {
            return;
        }
        let max_rows = (inner.h / LINE_HEIGHT).max(1) as usize;
        let output_slots = max_rows.saturating_sub(1);
        let total_out = self.lines.len();
        let end_idx = total_out.saturating_sub(self.scroll_from_bottom);
        let start_idx = end_idx.saturating_sub(output_slots);

        let prompt = self.prompt_prefix();
        let preedit = self.ime.composing_char();
        let cursor_on = focused && (ctx.tick / 30).is_multiple_of(2);

        canvas.with_clip(inner, |c| {
            let mut row = 0usize;
            for line in &self.lines[start_idx..end_idx] {
                let y = inner.y + (row as u32 * LINE_HEIGHT) as i32;
                c.draw_text(font, FONT_SIZE, inner.x, y, &line.text, line.color);
                row += 1;
            }

            // Active prompt + user input + IME preedit + blinking cursor
            let py = inner.y + (row as u32 * LINE_HEIGHT) as i32;
            let (pw, _) = c.draw_text(font, FONT_SIZE, inner.x, py, &prompt, 0xFF48_E898);
            let mut pen_x = inner.x + pw as i32;

            if !self.input.is_empty() {
                let (iw, _) = c.draw_text(font, FONT_SIZE, pen_x, py, &self.input, 0xFFF2_F8FF);
                pen_x += iw as i32;
            }

            if let Some(pre) = preedit {
                let mut buf = [0u8; 4];
                let ps = pre.encode_utf8(&mut buf);
                let (pre_w, _) = font.measure_str(FONT_SIZE, ps);
                let hl_w = pre_w.max(10);
                c.fill_rect_alpha(Rect::new(pen_x, py, hl_w, LINE_HEIGHT - 2), 0x5838_B4FF);
                c.draw_text(font, FONT_SIZE, pen_x, py, ps, 0xFFFF_FFFF);
                c.fill_rect(Rect::new(pen_x, py + LINE_HEIGHT as i32 - 3, hl_w, 2), 0xFF5C_D4FF);
                pen_x += pre_w as i32;
            }

            if cursor_on {
                c.fill_rect(Rect::new(pen_x + 1, py + 1, 7, LINE_HEIGHT - 4), 0xD878_E8FF);
            }
        });
    }

    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        ctx: &mut AppContext<'_>,
    ) -> AppAction {
        self.ensure_welcome(ctx.language);
        let layout = Self::compute_layout(rect);

        match event {
            InputEvent::MouseButton { buttons, x, y } => {
                let left_down = buttons.left && !self.prev_left;
                self.prev_left = buttons.left;
                if left_down && layout.ime_badge.contains(x, y) {
                    if let Some(ch) = self.ime.toggle_mode() {
                        self.input.push(ch);
                    }
                }
            }
            InputEvent::MouseScroll { delta_y, .. } => {
                if delta_y > 0 {
                    let max_scroll = self.lines.len().saturating_sub(1);
                    self.scroll_from_bottom = (self.scroll_from_bottom + 3).min(max_scroll);
                } else if delta_y < 0 {
                    self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(3);
                }
            }
            InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            } => {
                if modifiers.ctrl && code == KeyCode::L {
                    self.lines.clear();
                    self.scroll_from_bottom = 0;
                    return AppAction::None;
                }
                if modifiers.ctrl && code == KeyCode::C {
                    self.ime.reset();
                    let echo = format!("{}{}^C", self.prompt_prefix(), self.input);
                    self.push_colored(&echo, 0xFFFF_9C66);
                    self.input.clear();
                    return AppAction::None;
                }

                match code {
                    KeyCode::HangulToggle => {
                        if let Some(c) = self.ime.toggle_mode() {
                            self.input.push(c);
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(c) = self.ime.flush() {
                            self.input.push(c);
                        }
                        let cmd_line = core::mem::take(&mut self.input);
                        return self.execute_line(&cmd_line, ctx);
                    }
                    KeyCode::Backspace => {
                        let out = self.ime.process_backspace();
                        if !out.committed.is_empty() {
                            self.input.push_str(&out.committed);
                        }
                        if out.delete_backward {
                            self.input.pop();
                        }
                    }
                    KeyCode::ArrowUp => {
                        self.ime.reset();
                        if !self.history.is_empty() {
                            let next_idx = match self.history_idx {
                                None => self.history.len() - 1,
                                Some(i) => i.saturating_sub(1),
                            };
                            self.history_idx = Some(next_idx);
                            self.input = self.history[next_idx].clone();
                        }
                    }
                    KeyCode::ArrowDown => {
                        self.ime.reset();
                        if let Some(idx) = self.history_idx {
                            if idx + 1 < self.history.len() {
                                self.history_idx = Some(idx + 1);
                                self.input = self.history[idx + 1].clone();
                            } else {
                                self.history_idx = None;
                                self.input.clear();
                            }
                        }
                    }
                    KeyCode::PageUp => {
                        let max_scroll = self.lines.len().saturating_sub(1);
                        self.scroll_from_bottom = (self.scroll_from_bottom + 8).min(max_scroll);
                    }
                    KeyCode::PageDown => {
                        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(8);
                    }
                    _ => {
                        let out = self.ime.process_key(code, ch, modifiers);
                        if !out.committed.is_empty() {
                            self.input.push_str(&out.committed);
                        }
                    }
                }
            }
            _ => {}
        }

        AppAction::None
    }
}

struct TerminalLayout {
    header: Rect,
    ime_badge: Rect,
    body: Rect,
}

fn parse_theme(s: &str) -> Option<AeroThemeColor> {
    match s.trim().to_ascii_lowercase().as_str() {
        "sky" | "blue" => Some(AeroThemeColor::Sky),
        "frost" | "ice" | "white" => Some(AeroThemeColor::Frost),
        "aurora" | "teal" | "cyan" => Some(AeroThemeColor::Aurora),
        "graphite" | "dark" | "gray" => Some(AeroThemeColor::Graphite),
        "emerald" | "green" => Some(AeroThemeColor::Emerald),
        "ruby" | "red" => Some(AeroThemeColor::Ruby),
        _ => None,
    }
}

fn describe_update_status(status: &UpdateStatus) -> String {
    match status {
        UpdateStatus::Idle => String::from("Idle"),
        UpdateStatus::Checking => String::from("Checking for updates..."),
        UpdateStatus::UpToDate { current_version } => {
            format!("Up to date ({})", current_version)
        }
        UpdateStatus::Available(m) => {
            format!("Available: v{} ({}, {})", m.version, m.channel, format_bytes(m.package_size))
        }
        UpdateStatus::Downloading { progress_percent } => {
            format!("Downloading ({}%)", progress_percent)
        }
        UpdateStatus::Verifying => String::from("Verifying SHA-256 & Ed25519 signature..."),
        UpdateStatus::StagingToSlot {
            target_slot,
            progress_percent,
        } => format!(
            "Staging to {} ({}%)",
            format_slot_label(*target_slot),
            progress_percent
        ),
        UpdateStatus::ReadyToReboot {
            target_slot,
            new_version,
        } => format!(
            "Ready to reboot into {} (v{})",
            format_slot_label(*target_slot),
            new_version
        ),
        UpdateStatus::Failed(reason) => format!("Error: {}", reason),
    }
}
