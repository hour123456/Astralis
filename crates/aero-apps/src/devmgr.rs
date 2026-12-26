//! Windows 7 Aero Device Manager & System Information (`DeviceManagerApp` — 장치 관리자).
//!
//! Renders a categorized expandable hardware tree from `astralis_abi::HardwareInventory`
//! (CPU, SMBIOS DDR3/4/5 Memory DIMMs, GPU Display Adapters, Storage Controllers & Disks,
//! System/Motherboard & PCIe Devices, Network Adapters, Audio Controllers) with a rich
//! Properties card on the right for whichever category or device is selected.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use aero_wm::{
    draw_aero_badge, draw_aero_list_row, draw_aero_panel_card, draw_aero_separator, tr, Canvas,
    Rect, TextKey,
};
use astralis_abi::{HardwareInventory, InputEvent, KeyCode, Language};
use astralis_font::FontRenderer;

use crate::util::{
    draw_icon_audio, draw_icon_cpu, draw_icon_drive, draw_icon_gpu, draw_icon_memory,
    draw_icon_network, draw_icon_pci, format_bytes, format_ipv4, format_mac, format_slot_label,
};
use crate::{AppAction, AppContext};

const TREE_ROW_H: u32 = 24;

/// Top-level Device Manager hardware categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceCategory {
    Cpu,
    Memory,
    Gpu,
    Storage,
    SystemPci,
    Network,
    Audio,
}

const CATEGORIES: [DeviceCategory; 7] = [
    DeviceCategory::Cpu,
    DeviceCategory::Memory,
    DeviceCategory::Gpu,
    DeviceCategory::Storage,
    DeviceCategory::SystemPci,
    DeviceCategory::Network,
    DeviceCategory::Audio,
];

impl DeviceCategory {
    fn index(self) -> usize {
        match self {
            Self::Cpu => 0,
            Self::Memory => 1,
            Self::Gpu => 2,
            Self::Storage => 3,
            Self::SystemPci => 4,
            Self::Network => 5,
            Self::Audio => 6,
        }
    }

    fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Cpu, _) => tr(lang, TextKey::DevMgrCategoryCpu),
            (Self::Memory, _) => tr(lang, TextKey::DevMgrCategoryMemory),
            (Self::Gpu, _) => tr(lang, TextKey::DevMgrCategoryGpu),
            (Self::Storage, _) => tr(lang, TextKey::DevMgrCategoryStorage),
            (Self::SystemPci, Language::Korean) => "메인보드 및 시스템 장치",
            (Self::SystemPci, Language::English) => "System & PCIe Devices",
            (Self::Network, _) => tr(lang, TextKey::DevMgrCategoryNetwork),
            (Self::Audio, _) => tr(lang, TextKey::DevMgrCategoryAudio),
        }
    }
}

/// Identifies a flattened node in the Device Manager tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceNodeId {
    Category(DeviceCategory),
    CpuItem,
    MemoryDimm(usize),
    MemorySummary,
    GpuItem(usize),
    StorageItem(usize),
    SystemBoard,
    PciItem(usize),
    NetItem(usize),
    AudioItem(usize),
}

#[derive(Debug, Clone)]
struct TreeRow {
    id: DeviceNodeId,
    category: DeviceCategory,
    indent: u8,
    label: String,
    is_category: bool,
    expanded: bool,
}

/// Windows 7 Aero Device Manager & System Information viewer.
#[derive(Debug, Clone)]
pub struct DeviceManagerApp {
    expanded: [bool; 7],
    selected: DeviceNodeId,
    scroll_offset: usize,
    hover_row: Option<usize>,
    prev_left: bool,
}

impl Default for DeviceManagerApp {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceManagerApp {
    pub fn new() -> Self {
        Self {
            expanded: [true; 7],
            selected: DeviceNodeId::CpuItem,
            scroll_offset: 0,
            hover_row: None,
            prev_left: false,
        }
    }

    pub const fn selected_node(&self) -> DeviceNodeId {
        self.selected
    }

    pub fn select_node(&mut self, node: DeviceNodeId) {
        self.selected = node;
    }

    pub fn toggle_category(&mut self, cat: DeviceCategory) {
        let idx = cat.index();
        self.expanded[idx] = !self.expanded[idx];
    }

    fn build_tree(&self, hw: &HardwareInventory, lang: Language) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        for cat in CATEGORIES {
            let exp = self.expanded[cat.index()];
            rows.push(TreeRow {
                id: DeviceNodeId::Category(cat),
                category: cat,
                indent: 0,
                label: cat.label(lang).to_string(),
                is_category: true,
                expanded: exp,
            });
            if !exp {
                continue;
            }
            match cat {
                DeviceCategory::Cpu => {
                    let name = if hw.cpu.brand.is_empty() {
                        String::from("x86-64 Processor")
                    } else {
                        hw.cpu.brand.clone()
                    };
                    rows.push(TreeRow {
                        id: DeviceNodeId::CpuItem,
                        category: cat,
                        indent: 1,
                        label: name,
                        is_category: false,
                        expanded: false,
                    });
                }
                DeviceCategory::Memory => {
                    if hw.dimms.is_empty() {
                        rows.push(TreeRow {
                            id: DeviceNodeId::MemorySummary,
                            category: cat,
                            indent: 1,
                            label: format!("System RAM ({})", format_bytes(hw.memory_stats.total_bytes)),
                            is_category: false,
                            expanded: false,
                        });
                    } else {
                        for (i, d) in hw.dimms.iter().enumerate() {
                            rows.push(TreeRow {
                                id: DeviceNodeId::MemoryDimm(i),
                                category: cat,
                                indent: 1,
                                label: format!("{} ({} {} MiB)", d.slot_locator, d.memory_type, d.size_mib),
                                is_category: false,
                                expanded: false,
                            });
                        }
                    }
                }
                DeviceCategory::Gpu => {
                    for (i, g) in hw.gpus.iter().enumerate() {
                        let lbl = if g.model_name.is_empty() {
                            g.driver_name.clone()
                        } else {
                            g.model_name.clone()
                        };
                        rows.push(TreeRow {
                            id: DeviceNodeId::GpuItem(i),
                            category: cat,
                            indent: 1,
                            label: lbl,
                            is_category: false,
                            expanded: false,
                        });
                    }
                }
                DeviceCategory::Storage => {
                    for (i, s) in hw.storage_devices.iter().enumerate() {
                        let lbl = if s.model.is_empty() {
                            format!("{} ({})", s.name, s.bus.as_str())
                        } else {
                            format!("{} — {}", s.model, s.bus.as_str())
                        };
                        rows.push(TreeRow {
                            id: DeviceNodeId::StorageItem(i),
                            category: cat,
                            indent: 1,
                            label: lbl,
                            is_category: false,
                            expanded: false,
                        });
                    }
                }
                DeviceCategory::SystemPci => {
                    let board_lbl = if hw.motherboard_chipset.is_empty() {
                        match lang {
                            Language::Korean => String::from("시스템 보드 및 펌웨어"),
                            Language::English => String::from("System Board & Firmware"),
                        }
                    } else {
                        hw.motherboard_chipset.clone()
                    };
                    rows.push(TreeRow {
                        id: DeviceNodeId::SystemBoard,
                        category: cat,
                        indent: 1,
                        label: board_lbl,
                        is_category: false,
                        expanded: false,
                    });
                    for (i, p) in hw.pci_devices.iter().enumerate() {
                        let desc = if p.description.is_empty() {
                            format!("PCI {:04x}:{:04x}", p.vendor_id, p.device_id)
                        } else {
                            p.description.clone()
                        };
                        rows.push(TreeRow {
                            id: DeviceNodeId::PciItem(i),
                            category: cat,
                            indent: 1,
                            label: format!("{:02x}:{:02x}.{} {}", p.bus, p.device, p.function, desc),
                            is_category: false,
                            expanded: false,
                        });
                    }
                }
                DeviceCategory::Network => {
                    for (i, n) in hw.net_devices.iter().enumerate() {
                        rows.push(TreeRow {
                            id: DeviceNodeId::NetItem(i),
                            category: cat,
                            indent: 1,
                            label: format!("{} ({})", n.name, n.driver_name),
                            is_category: false,
                            expanded: false,
                        });
                    }
                }
                DeviceCategory::Audio => {
                    for (i, a) in hw.audio_devices.iter().enumerate() {
                        let lbl = if a.codec_name.is_empty() {
                            a.name.clone()
                        } else {
                            format!("{} ({})", a.name, a.codec_name)
                        };
                        rows.push(TreeRow {
                            id: DeviceNodeId::AudioItem(i),
                            category: cat,
                            indent: 1,
                            label: lbl,
                            is_category: false,
                            expanded: false,
                        });
                    }
                }
            }
        }
        rows
    }

    fn compute_layout(rect: Rect) -> DevMgrLayout {
        let header_h = 34u32.min(rect.h);
        let header = Rect::new(rect.x, rect.y, rect.w, header_h);
        let body = Rect::new(rect.x, header.bottom(), rect.w, rect.h.saturating_sub(header_h));
        let tree_w = (body.w * 46 / 100).clamp(180, 340);
        let tree_pane = Rect::new(body.x + 8, body.y + 8, tree_w.saturating_sub(12), body.h.saturating_sub(16));
        let detail_pane = Rect::new(
            tree_pane.right() + 10,
            body.y + 8,
            body.w.saturating_sub(tree_w + 14),
            body.h.saturating_sub(16),
        );
        DevMgrLayout {
            header,
            tree_pane,
            detail_pane,
        }
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        font: &FontRenderer<'_>,
        ctx: &mut AppContext<'_>,
        _focused: bool,
    ) {
        if rect.is_empty() {
            return;
        }
        let layout = Self::compute_layout(rect);
        let lang = ctx.language;
        let rows = self.build_tree(ctx.hw, lang);

        canvas.fill_rect(rect, 0xFFF3_F7FC);

        // Header banner
        canvas.fill_gradient_v(layout.header, 0xFFF5_F9FF, 0xFFDF_EBF7);
        draw_aero_separator(canvas, layout.header.x, layout.header.bottom() - 1, layout.header.w, false);

        let hdr_text = match lang {
            Language::Korean => format!(
                "{} — {} | {} | PCIe 장치 {}개",
                tr(lang, TextKey::AppDeviceManagerTitle),
                ctx.firmware.as_str(),
                format_slot_label(ctx.active_slot),
                ctx.hw.pci_devices.len()
            ),
            Language::English => format!(
                "{} — {} | {} | {} PCIe devices",
                tr(lang, TextKey::AppDeviceManagerTitle),
                ctx.firmware.as_str(),
                format_slot_label(ctx.active_slot),
                ctx.hw.pci_devices.len()
            ),
        };
        canvas.draw_text_clipped(
            font,
            13,
            layout.header.inset(10, 4),
            layout.header.x + 10,
            layout.header.y + 9,
            &hdr_text,
            0xFF10_345E,
        );

        // Left Tree Pane
        canvas.fill_rounded_rect(layout.tree_pane, 4, 0xFFFF_FFFF);
        canvas.stroke_rounded_rect(layout.tree_pane, 4, 0xFFB8_C8DA);

        let tree_inner = layout.tree_pane.inset(4, 4);
        let visible = (tree_inner.h / TREE_ROW_H).max(1) as usize;
        if self.scroll_offset >= rows.len() {
            self.scroll_offset = rows.len().saturating_sub(1);
        }
        let (_, th) = font.measure_str(13, "Ag한");

        canvas.with_clip(tree_inner, |c| {
            for vis_i in 0..visible {
                let idx = self.scroll_offset + vis_i;
                if idx >= rows.len() {
                    break;
                }
                let node = &rows[idx];
                let row = Rect::new(
                    tree_inner.x,
                    tree_inner.y + (vis_i as u32 * TREE_ROW_H) as i32,
                    tree_inner.w,
                    TREE_ROW_H - 1,
                );
                let selected = self.selected == node.id;
                let hovered = self.hover_row == Some(idx);
                draw_aero_list_row(c, row, "", None, selected, hovered, font);

                let base_x = row.x + 4 + (node.indent as i32 * 18);
                let iy = row.y + (row.h as i32 - 16) / 2;
                let mut text_x = base_x;

                if node.is_category {
                    let glyph = if node.expanded { "▾" } else { "▸" };
                    c.draw_text(font, 12, text_x, row.y + 5, glyph, 0xFF4C_6480);
                    text_x += 13;
                }

                draw_category_icon(c, node.category, text_x, iy);
                text_x += 20;

                let ty = row.y + (row.h as i32 - th as i32) / 2;
                let col = if selected {
                    0xFF0A_2442
                } else if node.is_category {
                    0xFF0E_3A6C
                } else {
                    0xFF1C_2634
                };
                c.draw_text_clipped(
                    font,
                    13,
                    Rect::from_ltrb(text_x, row.y, row.right() - 4, row.bottom()),
                    text_x,
                    ty,
                    &node.label,
                    col,
                );
            }
        });

        // Right Properties Card
        self.render_properties(canvas, layout.detail_pane, font, ctx);
    }

    fn render_properties(
        &self,
        canvas: &mut Canvas<'_>,
        area: Rect,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let (title, category, pairs) = build_device_properties(self.selected, ctx);
        let content = draw_aero_panel_card(canvas, area, Some(&title), font);
        if content.is_empty() {
            return;
        }

        // Status badge banner
        let badge_row = Rect::new(content.x, content.y, content.w, 26);
        draw_category_icon(canvas, category, badge_row.x, badge_row.y + 4);
        let ok_badge = Rect::new(badge_row.x + 22, badge_row.y + 2, 74, 20);
        draw_aero_badge(
            canvas,
            ok_badge,
            match lang {
                Language::Korean => "정상 작동",
                Language::English => "Working",
            },
            0xFF1D_9B5C,
            0xFFFF_FFFF,
            font,
        );
        canvas.draw_text_clipped(
            font,
            12,
            Rect::from_ltrb(ok_badge.right() + 8, badge_row.y, badge_row.right(), badge_row.bottom()),
            ok_badge.right() + 8,
            badge_row.y + 5,
            tr(lang, TextKey::DevMgrDriverStatusOk),
            0xFF28_5E3E,
        );

        draw_aero_separator(canvas, content.x, badge_row.bottom() + 4, content.w, false);

        // Structured key-value properties table
        let mut y = badge_row.bottom() + 12;
        let key_w = (content.w * 36 / 100).clamp(84, 150) as i32;
        canvas.with_clip(content, |c| {
            for (k, v) in &pairs {
                if y + 18 > content.bottom() {
                    break;
                }
                c.draw_text_clipped(
                    font,
                    12,
                    Rect::new(content.x, y, key_w as u32, 18),
                    content.x,
                    y,
                    k,
                    0xFF52_667C,
                );
                c.draw_text_clipped(
                    font,
                    13,
                    Rect::from_ltrb(content.x + key_w + 6, y, content.right(), y + 20),
                    content.x + key_w + 6,
                    y,
                    v,
                    0xFF12_2030,
                );
                y += 22;
            }
        });
    }

    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        ctx: &mut AppContext<'_>,
    ) -> AppAction {
        let layout = Self::compute_layout(rect);
        let rows = self.build_tree(ctx.hw, ctx.language);
        let tree_inner = layout.tree_pane.inset(4, 4);

        match event {
            InputEvent::MouseMove { x, y, .. } => {
                self.hover_row = if tree_inner.contains(x, y) {
                    let vis_i = ((y - tree_inner.y).max(0) as u32 / TREE_ROW_H) as usize;
                    let idx = self.scroll_offset + vis_i;
                    if idx < rows.len() {
                        Some(idx)
                    } else {
                        None
                    }
                } else {
                    None
                };
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let left_down = buttons.left && !self.prev_left;
                self.prev_left = buttons.left;
                if left_down && tree_inner.contains(x, y) {
                    let vis_i = ((y - tree_inner.y).max(0) as u32 / TREE_ROW_H) as usize;
                    let idx = self.scroll_offset + vis_i;
                    if let Some(node) = rows.get(idx) {
                        if let DeviceNodeId::Category(cat) = node.id {
                            if self.selected == node.id || x < tree_inner.x + 24 {
                                self.toggle_category(cat);
                            }
                        }
                        self.selected = node.id;
                    }
                }
            }
            InputEvent::MouseScroll { delta_y, .. } => {
                let max_s = rows.len().saturating_sub(1);
                if delta_y < 0 {
                    self.scroll_offset = (self.scroll_offset + 3).min(max_s);
                } else if delta_y > 0 {
                    self.scroll_offset = self.scroll_offset.saturating_sub(3);
                }
            }
            InputEvent::KeyDown { code, .. } => {
                let cur_pos = rows.iter().position(|r| r.id == self.selected).unwrap_or(0);
                match code {
                    KeyCode::ArrowDown => {
                        if cur_pos + 1 < rows.len() {
                            self.selected = rows[cur_pos + 1].id;
                        }
                    }
                    KeyCode::ArrowUp => {
                        if cur_pos > 0 {
                            self.selected = rows[cur_pos - 1].id;
                        }
                    }
                    KeyCode::Enter | KeyCode::Space => {
                        if let DeviceNodeId::Category(cat) = self.selected {
                            self.toggle_category(cat);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

struct DevMgrLayout {
    header: Rect,
    tree_pane: Rect,
    detail_pane: Rect,
}

fn draw_category_icon(canvas: &mut Canvas<'_>, cat: DeviceCategory, x: i32, y: i32) {
    match cat {
        DeviceCategory::Cpu => draw_icon_cpu(canvas, x, y),
        DeviceCategory::Memory => draw_icon_memory(canvas, x, y),
        DeviceCategory::Gpu => draw_icon_gpu(canvas, x, y),
        DeviceCategory::Storage => draw_icon_drive(canvas, x, y, 0xFF28_B868),
        DeviceCategory::SystemPci => draw_icon_pci(canvas, x, y),
        DeviceCategory::Network => draw_icon_network(canvas, x, y),
        DeviceCategory::Audio => draw_icon_audio(canvas, x, y),
    }
}

fn build_device_properties(
    node: DeviceNodeId,
    ctx: &AppContext<'_>,
) -> (String, DeviceCategory, Vec<(&'static str, String)>) {
    let hw = ctx.hw;
    let ko = ctx.language == Language::Korean;

    match node {
        DeviceNodeId::CpuItem | DeviceNodeId::Category(DeviceCategory::Cpu) => {
            let c = &hw.cpu;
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
            let temp = c
                .temperature_celsius
                .map(|t| format!("{} °C", t))
                .unwrap_or_else(|| String::from("N/A"));
            let title = if c.brand.is_empty() {
                String::from("x86-64 Processor")
            } else {
                c.brand.clone()
            };
            let pairs = vec![
                (if ko { "제조사" } else { "Vendor" }, c.vendor.clone()),
                (if ko { "아키텍처" } else { "Architecture" }, String::from("x86_64 (64-bit)")),
                (
                    if ko { "패밀리/모델" } else { "Family/Model" },
                    format!("Family {} / Model {} / Stepping {}", c.family, c.model, c.stepping),
                ),
                (
                    if ko { "코어 구성" } else { "Core Topology" },
                    format!("{} Physical / {} Logical", c.physical_cores, c.logical_cores),
                ),
                (
                    if ko { "클럭 속도" } else { "Clock Speed" },
                    format!("Base {} MHz / TSC {} MHz", c.base_freq_mhz, c.tsc_freq_mhz),
                ),
                (if ko { "명령어 확장" } else { "ISA Features" }, flags.join(", ")),
                (if ko { "패키지 온도" } else { "Temperature" }, temp),
            ];
            (title, DeviceCategory::Cpu, pairs)
        }
        DeviceNodeId::MemoryDimm(i) => {
            if let Some(d) = hw.dimms.get(i) {
                let title = format!("{} — {} {} MiB", d.slot_locator, d.memory_type, d.size_mib);
                let pairs = vec![
                    (if ko { "슬롯 위치" } else { "Slot Locator" }, d.slot_locator.clone()),
                    (if ko { "메모리 규격" } else { "Memory Type" }, d.memory_type.clone()),
                    (if ko { "모듈 용량" } else { "Capacity" }, format!("{} MiB", d.size_mib)),
                    (if ko { "동작 속도" } else { "Speed" }, format!("{} MT/s", d.speed_mts)),
                    (if ko { "제조사" } else { "Manufacturer" }, d.manufacturer.clone()),
                    (if ko { "부품 번호" } else { "Part Number" }, d.part_number.clone()),
                    (
                        if ko { "시스템 전체" } else { "System Total" },
                        format_bytes(hw.memory_stats.total_bytes),
                    ),
                ];
                return (title, DeviceCategory::Memory, pairs);
            }
            build_device_properties(DeviceNodeId::MemorySummary, ctx)
        }
        DeviceNodeId::MemorySummary | DeviceNodeId::Category(DeviceCategory::Memory) => {
            let m = &hw.memory_stats;
            let title = tr(ctx.language, TextKey::DevMgrCategoryMemory).to_string();
            let pairs = vec![
                (if ko { "전체 물리 RAM" } else { "Total Physical" }, format_bytes(m.total_bytes)),
                (if ko { "사용 가능 RAM" } else { "Usable RAM" }, format_bytes(m.usable_bytes)),
                (if ko { "사용 중" } else { "Used" }, format_bytes(m.used_bytes)),
                (if ko { "여유 메모리" } else { "Free" }, format_bytes(m.free_bytes)),
                (
                    if ko { "커널 힙" } else { "Kernel Heap" },
                    format!("{} / {}", format_bytes(m.kernel_heap_used), format_bytes(m.kernel_heap_total)),
                ),
                (if ko { "감지된 DIMM" } else { "SMBIOS DIMMs" }, format!("{}", hw.dimms.len())),
            ];
            (title, DeviceCategory::Memory, pairs)
        }
        DeviceNodeId::GpuItem(i) => {
            if let Some(g) = hw.gpus.get(i) {
                let title = if g.model_name.is_empty() {
                    g.driver_name.clone()
                } else {
                    g.model_name.clone()
                };
                let pairs = vec![
                    (if ko { "제조사" } else { "Vendor" }, g.vendor_name.clone()),
                    (if ko { "아키텍처" } else { "Architecture" }, g.architecture.clone()),
                    (if ko { "드라이버" } else { "Driver" }, g.driver_name.clone()),
                    ("PCI ID", format!("{:04X}:{:04X}", g.vendor_id, g.device_id)),
                    (if ko { "비디오 메모리" } else { "VRAM" }, format_bytes(g.vram_bytes)),
                    (
                        if ko { "현재 해상도" } else { "Current Mode" },
                        format!(
                            "{}x{} @ {}Hz ({}bpp)",
                            g.current_mode.width, g.current_mode.height, g.current_mode.refresh_hz, g.current_mode.bpp
                        ),
                    ),
                    (
                        if ko { "가속 기능" } else { "Acceleration" },
                        format!(
                            "PAT-WC: {}, HW Cursor: {}, DirtyRect: {}",
                            g.pat_wc_enabled, g.hw_cursor_supported, g.dirty_rect_supported
                        ),
                    ),
                ];
                return (title, DeviceCategory::Gpu, pairs);
            }
            build_device_properties(DeviceNodeId::Category(DeviceCategory::Gpu), ctx)
        }
        DeviceNodeId::Category(DeviceCategory::Gpu) => {
            let title = tr(ctx.language, TextKey::DevMgrCategoryGpu).to_string();
            let pairs = vec![
                (if ko { "어댑터 수" } else { "Adapters" }, format!("{}", hw.gpus.len())),
                (
                    if ko { "현재 해상도" } else { "Resolution" },
                    format!("{}x{}", ctx.resolution.0, ctx.resolution.1),
                ),
            ];
            (title, DeviceCategory::Gpu, pairs)
        }
        DeviceNodeId::StorageItem(i) => {
            if let Some(s) = hw.storage_devices.get(i) {
                let title = if s.model.is_empty() { s.name.clone() } else { s.model.clone() };
                let media = if s.read_only {
                    "Read-Only Optical/Media"
                } else if s.is_ssd {
                    "Solid State Drive (SSD)"
                } else {
                    "Hard Disk Drive (HDD)"
                };
                let pairs = vec![
                    (if ko { "장치 이름" } else { "Device Name" }, s.name.clone()),
                    (if ko { "버스 유형" } else { "Bus Type" }, s.bus.as_str().to_string()),
                    (if ko { "모델명" } else { "Model" }, s.model.clone()),
                    (if ko { "일련 번호" } else { "Serial" }, s.serial.clone()),
                    (
                        if ko { "전체 용량" } else { "Capacity" },
                        format!("{} ({} sectors x {}B)", format_bytes(s.capacity_bytes()), s.total_sectors, s.sector_size),
                    ),
                    (if ko { "미디어 유형" } else { "Media Type" }, media.to_string()),
                    (if ko { "링크 속도" } else { "Link Speed" }, s.link_speed.clone()),
                ];
                return (title, DeviceCategory::Storage, pairs);
            }
            build_device_properties(DeviceNodeId::Category(DeviceCategory::Storage), ctx)
        }
        DeviceNodeId::Category(DeviceCategory::Storage) => {
            let title = tr(ctx.language, TextKey::DevMgrCategoryStorage).to_string();
            let pairs = vec![(
                if ko { "감지된 디스크" } else { "Detected Drives" },
                format!("{}", hw.storage_devices.len()),
            )];
            (title, DeviceCategory::Storage, pairs)
        }
        DeviceNodeId::SystemBoard | DeviceNodeId::Category(DeviceCategory::SystemPci) => {
            let title = if ko {
                String::from("메인보드 및 시스템 펌웨어")
            } else {
                String::from("Motherboard & System Firmware")
            };
            let pairs = vec![
                (if ko { "펌웨어" } else { "Firmware" }, ctx.firmware.as_str().to_string()),
                (if ko { "활성 부팅 슬롯" } else { "Active Slot" }, format_slot_label(ctx.active_slot).to_string()),
                (
                    if ko { "부팅 모드" } else { "Boot Mode" },
                    hw.boot_mode.map(|b| b.as_str()).unwrap_or("unknown").to_string(),
                ),
                (if ko { "칩셋" } else { "Chipset" }, hw.motherboard_chipset.clone()),
                (
                    if ko { "하이퍼바이저" } else { "Hypervisor" },
                    hw.hypervisor.clone().unwrap_or_else(|| String::from("Bare Metal")),
                ),
                (if ko { "PCIe 장치 수" } else { "PCIe Devices" }, format!("{}", hw.pci_devices.len())),
            ];
            (title, DeviceCategory::SystemPci, pairs)
        }
        DeviceNodeId::PciItem(i) => {
            if let Some(p) = hw.pci_devices.get(i) {
                let title = if p.description.is_empty() {
                    format!("PCI {:02x}:{:02x}.{}", p.bus, p.device, p.function)
                } else {
                    p.description.clone()
                };
                let pairs = vec![
                    (if ko { "PCI 주소" } else { "BDF Location" }, format!("{:02x}:{:02x}.{}", p.bus, p.device, p.function)),
                    (if ko { "벤더/장치 ID" } else { "Vendor:Device" }, format!("{:04X}:{:04X}", p.vendor_id, p.device_id)),
                    (
                        if ko { "클래스 코드" } else { "Class Code" },
                        format!("Class {:02X} / Sub {:02X} / ProgIF {:02X}", p.class_code, p.subclass, p.prog_if),
                    ),
                    (if ko { "리비전 / IRQ" } else { "Rev / IRQ" }, format!("Rev {:02X} / IRQ {}", p.revision, p.irq_line)),
                    (
                        if ko { "바인딩 드라이버" } else { "Bound Driver" },
                        p.driver_bound.clone().unwrap_or_else(|| String::from("None")),
                    ),
                ];
                return (title, DeviceCategory::SystemPci, pairs);
            }
            build_device_properties(DeviceNodeId::SystemBoard, ctx)
        }
        DeviceNodeId::NetItem(i) => {
            if let Some(n) = hw.net_devices.get(i) {
                let title = format!("{} — {}", n.name, n.driver_name);
                let pairs = vec![
                    (if ko { "인터페이스" } else { "Interface" }, n.name.clone()),
                    (if ko { "드라이버" } else { "Driver" }, n.driver_name.clone()),
                    (if ko { "MAC 주소" } else { "MAC Address" }, format_mac(n.mac)),
                    (
                        if ko { "링크 상태" } else { "Link Status" },
                        format!("{} ({} Mbps)", if n.link_up { "UP" } else { "DOWN" }, n.speed_mbps),
                    ),
                    (
                        if ko { "IPv4 주소" } else { "IPv4 Address" },
                        n.ipv4_addr.map(format_ipv4).unwrap_or_else(|| String::from("Unassigned")),
                    ),
                    (
                        if ko { "게이트웨이 / DNS" } else { "Gateway / DNS" },
                        format!(
                            "{} / {}",
                            n.gateway.map(format_ipv4).unwrap_or_else(|| String::from("-")),
                            n.dns_server.map(format_ipv4).unwrap_or_else(|| String::from("-"))
                        ),
                    ),
                    (if ko { "패킷 통계" } else { "Packets" }, format!("RX {} / TX {}", n.rx_packets, n.tx_packets)),
                ];
                return (title, DeviceCategory::Network, pairs);
            }
            build_device_properties(DeviceNodeId::Category(DeviceCategory::Network), ctx)
        }
        DeviceNodeId::Category(DeviceCategory::Network) => {
            let title = tr(ctx.language, TextKey::DevMgrCategoryNetwork).to_string();
            let pairs = vec![(
                if ko { "네트워크 어댑터" } else { "Adapters" },
                format!("{}", hw.net_devices.len()),
            )];
            (title, DeviceCategory::Network, pairs)
        }
        DeviceNodeId::AudioItem(i) => {
            if let Some(a) = hw.audio_devices.get(i) {
                let title = a.name.clone();
                let pairs = vec![
                    (if ko { "컨트롤러" } else { "Controller" }, a.name.clone()),
                    (if ko { "오디오 코덱" } else { "HDA Codec" }, a.codec_name.clone()),
                    ("PCI ID", format!("{:04X}:{:04X}", a.vendor_id, a.device_id)),
                    (if ko { "샘플레이트" } else { "Sample Rate" }, format!("{} Hz ({} ch)", a.sample_rate_hz, a.channels)),
                    (
                        if ko { "볼륨 상태" } else { "Volume" },
                        format!("{}%{}", a.volume_percent, if a.muted { " (Muted)" } else { "" }),
                    ),
                ];
                return (title, DeviceCategory::Audio, pairs);
            }
            build_device_properties(DeviceNodeId::Category(DeviceCategory::Audio), ctx)
        }
        DeviceNodeId::Category(DeviceCategory::Audio) => {
            let title = tr(ctx.language, TextKey::DevMgrCategoryAudio).to_string();
            let pairs = vec![(
                if ko { "오디오 컨트롤러" } else { "Audio Devices" },
                format!("{}", hw.audio_devices.len()),
            )];
            (title, DeviceCategory::Audio, pairs)
        }
    }
}
