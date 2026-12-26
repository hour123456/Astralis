//! Windows 7 Aero Task Manager (`TaskManagerApp` — 작업 관리자).
//!
//! Includes 3 Aero tabs:
//! 1. **Processes (`프로세스`)**: Live `TaskInfo` table with selection & `"작업 끝내기"` (`KillTask`).
//! 2. **Performance (`성능`)**: Iconic Windows 7 green-grid 60-sample live CPU waveform graph,
//!    memory usage progress bar, SMBIOS DDR3/4/5 DIMM summary cards, uptime & core count.
//! 3. **Kernel Log (`시스템 로그`)**: Scrollable `dmesg` console viewer.

use alloc::format;

use aero_wm::{
    draw_aero_button, draw_aero_list_row, draw_aero_panel_card, draw_aero_progress_bar,
    draw_aero_separator, draw_aero_tab, tr, Canvas, Rect, TextKey,
};
use astralis_abi::{InputEvent, KeyCode, Language};
use astralis_font::FontRenderer;
use kernel_sched::TaskState;

use crate::util::{format_bytes, format_slot_label, format_uptime_secs};
use crate::{AppAction, AppContext};

const ROW_H: u32 = 22;

/// Active tab within [`TaskManagerApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskManagerTab {
    #[default]
    Processes,
    Performance,
    KernelLog,
}

const TABS: [TaskManagerTab; 3] = [
    TaskManagerTab::Processes,
    TaskManagerTab::Performance,
    TaskManagerTab::KernelLog,
];

impl TaskManagerTab {
    fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Processes, _) => tr(lang, TextKey::TaskMgrTabProcesses),
            (Self::Performance, _) => tr(lang, TextKey::TaskMgrTabPerformance),
            (Self::KernelLog, Language::Korean) => "시스템 로그",
            (Self::KernelLog, Language::English) => "Kernel Log",
        }
    }
}

/// Windows 7 Aero Task Manager with Processes, Performance (60-sample CPU graph), and Kernel Log.
#[derive(Debug, Clone)]
pub struct TaskManagerApp {
    active_tab: TaskManagerTab,
    selected_task_idx: Option<usize>,
    proc_scroll: usize,
    log_scroll_from_bottom: usize,
    hover_tab: Option<usize>,
    hover_row: Option<usize>,
    hover_end_btn: bool,
    hover_latest_btn: bool,
    prev_left: bool,
}

impl Default for TaskManagerApp {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskManagerApp {
    pub fn new() -> Self {
        Self {
            active_tab: TaskManagerTab::Processes,
            selected_task_idx: Some(0),
            proc_scroll: 0,
            log_scroll_from_bottom: 0,
            hover_tab: None,
            hover_row: None,
            hover_end_btn: false,
            hover_latest_btn: false,
            prev_left: false,
        }
    }

    pub const fn active_tab(&self) -> TaskManagerTab {
        self.active_tab
    }

    pub fn set_tab(&mut self, tab: TaskManagerTab) {
        self.active_tab = tab;
    }

    pub const fn selected_task_index(&self) -> Option<usize> {
        self.selected_task_idx
    }

    fn compute_layout(rect: Rect) -> TaskMgrLayout {
        let tab_bar_h = 30u32;
        let status_h = 26u32;
        let tab_bar = Rect::new(rect.x, rect.y, rect.w, tab_bar_h.min(rect.h));
        let status = Rect::new(
            rect.x,
            rect.bottom() - status_h.min(rect.h) as i32,
            rect.w,
            status_h.min(rect.h),
        );
        let page = Rect::new(
            rect.x,
            tab_bar.bottom(),
            rect.w,
            (status.y - tab_bar.bottom()).max(0) as u32,
        );

        let mut tab_rects = [Rect::EMPTY; 3];
        let tw = ((rect.w.saturating_sub(24)) / 3).clamp(90, 160);
        for (i, slot) in tab_rects.iter_mut().enumerate() {
            *slot = Rect::new(rect.x + 8 + (i as u32 * (tw + 4)) as i32, rect.y + 4, tw, 26);
        }

        let proc_footer_h = 36u32;
        let proc_header = Rect::new(page.x + 8, page.y + 8, page.w.saturating_sub(16), 22);
        let proc_list = Rect::new(
            page.x + 8,
            proc_header.bottom(),
            page.w.saturating_sub(16),
            page.h.saturating_sub(proc_header.h + proc_footer_h + 14),
        );
        let end_task_btn = Rect::new(
            page.right() - 134,
            page.bottom() - 32,
            126,
            26,
        );
        let latest_log_btn = Rect::new(
            page.right() - 134,
            page.bottom() - 32,
            126,
            26,
        );

        TaskMgrLayout {
            tab_bar,
            tab_rects,
            page,
            proc_header,
            proc_list,
            end_task_btn,
            latest_log_btn,
            status,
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

        if let Some(sel) = self.selected_task_idx {
            if sel >= ctx.tasks.len() {
                self.selected_task_idx = ctx.tasks.len().checked_sub(1);
            }
        }

        // Background
        canvas.fill_rect(rect, 0xFFF4_F7FB);

        // Tab strip
        canvas.fill_gradient_v(layout.tab_bar, 0xFFEA_F0F8, 0xFFDC_E5F0);
        draw_aero_separator(canvas, layout.tab_bar.x, layout.tab_bar.bottom() - 1, layout.tab_bar.w, false);
        for (i, tab) in TABS.iter().enumerate() {
            draw_aero_tab(
                canvas,
                layout.tab_rects[i],
                tab.label(lang),
                self.active_tab == *tab,
                self.hover_tab == Some(i),
                font,
            );
        }

        match self.active_tab {
            TaskManagerTab::Processes => self.render_processes(canvas, &layout, font, ctx),
            TaskManagerTab::Performance => self.render_performance(canvas, &layout, font, ctx),
            TaskManagerTab::KernelLog => self.render_kernel_log(canvas, &layout, font, ctx),
        }

        // Bottom Aero status bar
        canvas.fill_gradient_v(layout.status, 0xFFE8_EFF7, 0xFFD9_E3F0);
        draw_aero_separator(canvas, layout.status.x, layout.status.y, layout.status.w, false);

        let cur_cpu = ctx.cpu_history.last().copied().unwrap_or(0);
        let mem = &ctx.hw.memory_stats;
        let mem_pct = mem
            .used_bytes
            .saturating_mul(100)
            .checked_div(mem.total_bytes)
            .unwrap_or(0)
            .min(100);
        let status_str = match lang {
            Language::Korean => format!(
                "프로세스: {}   |   CPU 사용률: {}%   |   물리 메모리: {}%",
                ctx.tasks.len(),
                cur_cpu,
                mem_pct
            ),
            Language::English => format!(
                "Processes: {}   |   CPU Usage: {}%   |   Physical Memory: {}%",
                ctx.tasks.len(),
                cur_cpu,
                mem_pct
            ),
        };
        let (_, sh) = font.measure_str(12, &status_str);
        let sy = layout.status.y + (layout.status.h as i32 - sh as i32) / 2;
        canvas.draw_text_clipped(
            font,
            12,
            layout.status.inset(8, 2),
            layout.status.x + 8,
            sy,
            &status_str,
            0xFF20_344A,
        );
    }

    fn render_processes(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &TaskMgrLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let hdr = layout.proc_header;
        let list = layout.proc_list;

        // Table frame
        let table_box = hdr.union(list);
        canvas.fill_rect(table_box, 0xFFFF_FFFF);
        canvas.stroke_rect(table_box, 0xFFB4_C4D6);

        // Header strip
        canvas.fill_gradient_v(hdr, 0xFFFA_FCFF, 0xFFE6_EEF8);
        draw_aero_separator(canvas, hdr.x, hdr.bottom() - 1, hdr.w, false);

        let col_pid = hdr.x + 8;
        let col_name = hdr.x + 62;
        let col_state = hdr.x + (hdr.w as i32 * 52 / 100);
        let col_core = hdr.x + (hdr.w as i32 * 71 / 100);
        let col_mem = hdr.x + (hdr.w as i32 * 83 / 100);
        let core_lbl = match lang {
            Language::Korean => "코어",
            Language::English => "Core",
        };
        let (_, hh) = font.measure_str(12, "Ag한");
        let hy = hdr.y + (hdr.h as i32 - hh as i32) / 2;

        canvas.draw_text_clipped(font, 12, hdr, col_pid, hy, tr(lang, TextKey::TaskMgrColPid), 0xFF34_4A62);
        canvas.draw_text_clipped(font, 12, hdr, col_name, hy, tr(lang, TextKey::TaskMgrColName), 0xFF34_4A62);
        canvas.draw_text_clipped(font, 12, hdr, col_state, hy, tr(lang, TextKey::TaskMgrColState), 0xFF34_4A62);
        canvas.draw_text_clipped(font, 12, hdr, col_core, hy, core_lbl, 0xFF34_4A62);
        canvas.draw_text_clipped(font, 12, hdr, col_mem, hy, tr(lang, TextKey::TaskMgrColMemory), 0xFF34_4A62);

        let visible = (list.h / ROW_H).max(1) as usize;
        let (_, th) = font.measure_str(13, "Ag한");

        canvas.with_clip(list, |c| {
            for vis_i in 0..visible {
                let idx = self.proc_scroll + vis_i;
                if idx >= ctx.tasks.len() {
                    break;
                }
                let task = &ctx.tasks[idx];
                let row = Rect::new(
                    list.x + 2,
                    list.y + 1 + (vis_i as u32 * ROW_H) as i32,
                    list.w.saturating_sub(4),
                    ROW_H - 1,
                );
                let selected = self.selected_task_idx == Some(idx);
                let hovered = self.hover_row == Some(idx);
                if !selected && !hovered && idx % 2 == 1 {
                    c.fill_rect(row, 0xFFF7_FAFD);
                }
                draw_aero_list_row(c, row, "", None, selected, hovered, font);

                let ty = row.y + (row.h as i32 - th as i32) / 2;
                let fg = if selected { 0xFF0A_2442 } else { 0xFF16_202E };
                let pid_s = format!("{}", task.pid.as_u64());
                let state_s = localized_task_state(task.state, lang);
                let core_s = format!("CPU #{}", task.core_id);
                let mem_s = format!("{} KiB", task.memory_kb);

                c.draw_text_clipped(font, 13, Rect::from_ltrb(col_pid, row.y, col_name - 4, row.bottom()), col_pid, ty, &pid_s, fg);
                c.draw_text_clipped(font, 13, Rect::from_ltrb(col_name, row.y, col_state - 4, row.bottom()), col_name, ty, &task.name, fg);
                c.draw_text_clipped(font, 12, Rect::from_ltrb(col_state, row.y, col_core - 4, row.bottom()), col_state, ty + 1, state_s, state_color(task.state));
                c.draw_text_clipped(font, 12, Rect::from_ltrb(col_core, row.y, col_mem - 4, row.bottom()), col_core, ty + 1, &core_s, 0xFF42_566C);
                c.draw_text_clipped(font, 12, Rect::from_ltrb(col_mem, row.y, row.right() - 4, row.bottom()), col_mem, ty + 1, &mem_s, 0xFF42_566C);
            }
        });

        // Bottom hint & End Task button
        let can_kill = self
            .selected_task_idx
            .and_then(|i| ctx.tasks.get(i))
            .map(|t| t.pid.as_u64() != 0)
            .unwrap_or(false);
        let end_lbl = match lang {
            Language::Korean => "작업 끝내기",
            Language::English => "End Task",
        };
        draw_aero_button(
            canvas,
            layout.end_task_btn,
            end_lbl,
            false,
            self.hover_end_btn,
            false,
            !can_kill,
            font,
        );

        if let Some(task) = self.selected_task_idx.and_then(|i| ctx.tasks.get(i)) {
            let info = match lang {
                Language::Korean => format!(
                    "선택됨: {} (PID {}, 우선순위: {}, 틱: {})",
                    task.name,
                    task.pid.as_u64(),
                    task.priority.as_str(),
                    task.cpu_ticks
                ),
                Language::English => format!(
                    "Selected: {} (PID {}, Priority: {}, Ticks: {})",
                    task.name,
                    task.pid.as_u64(),
                    task.priority.as_str(),
                    task.cpu_ticks
                ),
            };
            canvas.draw_text_clipped(
                font,
                12,
                Rect::from_ltrb(layout.page.x + 10, layout.end_task_btn.y, layout.end_task_btn.x - 10, layout.page.bottom()),
                layout.page.x + 10,
                layout.end_task_btn.y + 6,
                &info,
                0xFF40_546A,
            );
        }
    }

    fn render_performance(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &TaskMgrLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let inner = layout.page.inset(10, 8);
        if inner.is_empty() {
            return;
        }

        // 1. CPU Usage Card with iconic Windows 7 Green-Grid 60-sample Oscilloscope
        let cpu_card_h = (inner.h * 46 / 100).clamp(112, 185);
        let cpu_card = Rect::new(inner.x, inner.y, inner.w, cpu_card_h);
        let cpu_title = format!(
            "{} — {}",
            tr(lang, TextKey::TaskMgrCpuUsage),
            if ctx.hw.cpu.brand.is_empty() {
                "x86_64 CPU"
            } else {
                &ctx.hw.cpu.brand
            }
        );
        let cpu_content = draw_aero_panel_card(canvas, cpu_card, Some(&cpu_title), font);

        let cur_cpu = ctx.cpu_history.last().copied().unwrap_or(0).min(100);
        let meter_w = 68u32.min(cpu_content.w / 4);
        let meter_rect = Rect::new(cpu_content.x, cpu_content.y, meter_w, cpu_content.h);
        let graph_rect = Rect::new(
            meter_rect.right() + 10,
            cpu_content.y,
            cpu_content.w.saturating_sub(meter_w + 10),
            cpu_content.h,
        );

        // Classic Windows 7 segmented vertical LED CPU meter on left
        draw_cpu_led_meter(canvas, meter_rect, cur_cpu, font);

        // Iconic Windows 7 Green-Grid 60-sample Live CPU Waveform Graph
        draw_win7_cpu_graph(canvas, graph_rect, ctx.cpu_history, ctx.tick);

        // 2. Memory Usage & SMBIOS DDR3/4/5 DIMM Summary Cards
        let mid_y = cpu_card.bottom() + 8;
        let remaining_h = (inner.bottom() - mid_y).max(0) as u32;
        let mem_card_h = (remaining_h * 56 / 100).clamp(76, 130);
        let mem_card = Rect::new(inner.x, mid_y, inner.w, mem_card_h);
        let mem_content = draw_aero_panel_card(
            canvas,
            mem_card,
            Some(tr(lang, TextKey::TaskMgrMemoryUsage)),
            font,
        );

        let mem = &ctx.hw.memory_stats;
        let mem_pct = mem
            .used_bytes
            .saturating_mul(100)
            .checked_div(mem.total_bytes)
            .unwrap_or(0)
            .min(100) as u8;
        let bar_rect = Rect::new(mem_content.x, mem_content.y + 2, mem_content.w, 16);
        draw_aero_progress_bar(canvas, bar_rect, mem_pct, ctx.tick as u32);

        let mem_line = match lang {
            Language::Korean => format!(
                "사용 중: {} / 전체: {} ({}%)  |  여유: {}  |  커널 힙: {}/{}",
                format_bytes(mem.used_bytes),
                format_bytes(mem.total_bytes),
                mem_pct,
                format_bytes(mem.free_bytes),
                format_bytes(mem.kernel_heap_used),
                format_bytes(mem.kernel_heap_total),
            ),
            Language::English => format!(
                "In Use: {} / Total: {} ({}%)  |  Free: {}  |  Kernel Heap: {}/{}",
                format_bytes(mem.used_bytes),
                format_bytes(mem.total_bytes),
                mem_pct,
                format_bytes(mem.free_bytes),
                format_bytes(mem.kernel_heap_used),
                format_bytes(mem.kernel_heap_total),
            ),
        };
        canvas.draw_text_clipped(
            font,
            12,
            mem_content,
            mem_content.x,
            bar_rect.bottom() + 6,
            &mem_line,
            0xFF1C_2E42,
        );

        // SMBIOS DDR3/4/5 DIMM summary pills
        let dimm_y = bar_rect.bottom() + 24;
        if dimm_y + 18 <= mem_content.bottom() {
            if ctx.hw.dimms.is_empty() {
                let no_dimm = match lang {
                    Language::Korean => "SMBIOS DIMM 정보 없음 (물리 메모리 맵 기준)",
                    Language::English => "No SMBIOS Type-17 DIMM entries reported",
                };
                canvas.draw_text_clipped(font, 12, mem_content, mem_content.x, dimm_y, no_dimm, 0xFF64_768A);
            } else {
                let count = ctx.hw.dimms.len().min(3);
                let gap = 8u32;
                let pill_w = (mem_content.w.saturating_sub(gap * (count as u32 - 1))) / count as u32;
                for (i, d) in ctx.hw.dimms.iter().take(count).enumerate() {
                    let pill = Rect::new(
                        mem_content.x + (i as u32 * (pill_w + gap)) as i32,
                        dimm_y,
                        pill_w,
                        22,
                    );
                    canvas.fill_rounded_gradient_v(pill, 3, 0xFFEE_F6FF, 0xFFDC_EBF9);
                    canvas.stroke_rounded_rect(pill, 3, 0xFF9E_BCD8);
                    let txt = format!(
                        "{}: {} {} MiB @ {} MT/s",
                        d.slot_locator, d.memory_type, d.size_mib, d.speed_mts
                    );
                    canvas.draw_text_clipped(font, 12, pill.inset(6, 2), pill.x + 6, pill.y + 4, &txt, 0xFF12_3052);
                }
            }
        }

        // 3. Bottom System Summary Card (Cores, Uptime, Firmware, Active Slot)
        let bot_y = mem_card.bottom() + 8;
        let bot_h = (inner.bottom() - bot_y).max(0) as u32;
        if bot_h >= 40 {
            let bot_card = Rect::new(inner.x, bot_y, inner.w, bot_h);
            let bot_content = draw_aero_panel_card(canvas, bot_card, None, font);
            // Assume tick ~= 10ms or 16ms; convert cleanly to seconds (tick / 60).
            let uptime_str = format_uptime_secs(ctx.tick / 60, lang);
            let line1 = match lang {
                Language::Korean => format!(
                    "코어: 물리 {} / 논리 {}   |   {}: {}   |   프로세스: {}",
                    ctx.hw.cpu.physical_cores.max(1),
                    ctx.hw.cpu.logical_cores.max(1),
                    tr(lang, TextKey::TaskMgrUptime),
                    uptime_str,
                    ctx.tasks.len()
                ),
                Language::English => format!(
                    "Cores: {} physical / {} logical   |   {}: {}   |   Processes: {}",
                    ctx.hw.cpu.physical_cores.max(1),
                    ctx.hw.cpu.logical_cores.max(1),
                    tr(lang, TextKey::TaskMgrUptime),
                    uptime_str,
                    ctx.tasks.len()
                ),
            };
            let line2 = match lang {
                Language::Korean => format!(
                    "펌웨어: {}   |   부팅 슬롯: {}   |   OS 버전: {}",
                    ctx.firmware.as_str(),
                    format_slot_label(ctx.active_slot),
                    ctx.os_version
                ),
                Language::English => format!(
                    "Firmware: {}   |   Active Slot: {}   |   OS Version: {}",
                    ctx.firmware.as_str(),
                    format_slot_label(ctx.active_slot),
                    ctx.os_version
                ),
            };
            canvas.draw_text_clipped(font, 13, bot_content, bot_content.x, bot_content.y, &line1, 0xFF14_263C);
            if bot_content.h >= 34 {
                canvas.draw_text_clipped(font, 12, bot_content, bot_content.x, bot_content.y + 18, &line2, 0xFF4A_5E74);
            }
        }
    }

    fn render_kernel_log(
        &self,
        canvas: &mut Canvas<'_>,
        layout: &TaskMgrLayout,
        font: &FontRenderer<'_>,
        ctx: &AppContext<'_>,
    ) {
        let lang = ctx.language;
        let box_rect = Rect::new(
            layout.page.x + 8,
            layout.page.y + 8,
            layout.page.w.saturating_sub(16),
            layout.page.h.saturating_sub(48),
        );
        canvas.fill_rounded_rect(box_rect, 4, 0xFF0B_1420);
        canvas.stroke_rounded_rect(box_rect, 4, 0xFF48_6480);

        let inner = box_rect.inset(8, 6);
        let line_h = 17u32;
        let visible = (inner.h / line_h).max(1) as usize;
        let total = ctx.dmesg.len();
        let end = total.saturating_sub(self.log_scroll_from_bottom);
        let start = end.saturating_sub(visible);

        canvas.with_clip(inner, |c| {
            if ctx.dmesg.is_empty() {
                let empty = match lang {
                    Language::Korean => "(커널 로그가 비어 있습니다)",
                    Language::English => "(Kernel dmesg ring buffer is empty)",
                };
                c.draw_text(font, 13, inner.x, inner.y, empty, 0xFF7A_92AA);
            } else {
                for (row, entry) in ctx.dmesg[start..end].iter().enumerate() {
                    let y = inner.y + (row as u32 * line_h) as i32;
                    let col = if entry.contains("ERR") || entry.contains("FAIL") || entry.contains("PANIC") {
                        0xFFFF_7C7C
                    } else if entry.contains("WARN") {
                        0xFFFF_CE68
                    } else if entry.contains("OK") || entry.contains("INIT") {
                        0xFF6E_E89E
                    } else {
                        0xFFD8_E6F4
                    };
                    let numbered = format!("{:>4} | {}", start + row + 1, entry);
                    c.draw_text(font, 12, inner.x, y, &numbered, col);
                }
            }
        });

        let latest_lbl = match lang {
            Language::Korean => "최신 로그로",
            Language::English => "Jump to Latest",
        };
        draw_aero_button(
            canvas,
            layout.latest_log_btn,
            latest_lbl,
            false,
            self.hover_latest_btn,
            false,
            self.log_scroll_from_bottom == 0,
            font,
        );

        let count_lbl = match lang {
            Language::Korean => format!("커널 로그 항목: {}줄 (마우스 휠로 스크롤)", total),
            Language::English => format!("Kernel log entries: {} lines (scroll with mouse wheel)", total),
        };
        canvas.draw_text_clipped(
            font,
            12,
            Rect::from_ltrb(layout.page.x + 10, layout.latest_log_btn.y, layout.latest_log_btn.x - 10, layout.page.bottom()),
            layout.page.x + 10,
            layout.latest_log_btn.y + 6,
            &count_lbl,
            0xFF40_546A,
        );
    }

    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        ctx: &mut AppContext<'_>,
    ) -> AppAction {
        let layout = Self::compute_layout(rect);
        match event {
            InputEvent::MouseMove { x, y, .. } => {
                self.hover_tab = layout.tab_rects.iter().position(|r| r.contains(x, y));
                self.hover_end_btn =
                    self.active_tab == TaskManagerTab::Processes && layout.end_task_btn.contains(x, y);
                self.hover_latest_btn =
                    self.active_tab == TaskManagerTab::KernelLog && layout.latest_log_btn.contains(x, y);
                self.hover_row = if self.active_tab == TaskManagerTab::Processes
                    && layout.proc_list.contains(x, y)
                {
                    let rel_y = (y - (layout.proc_list.y + 1)).max(0) as u32;
                    let idx = self.proc_scroll + (rel_y / ROW_H) as usize;
                    if idx < ctx.tasks.len() {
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
                if !left_down {
                    return AppAction::None;
                }

                if let Some(ti) = layout.tab_rects.iter().position(|r| r.contains(x, y)) {
                    self.active_tab = TABS[ti];
                    return AppAction::None;
                }

                match self.active_tab {
                    TaskManagerTab::Processes => {
                        if layout.end_task_btn.contains(x, y) {
                            if let Some(task) = self.selected_task_idx.and_then(|i| ctx.tasks.get(i)) {
                                if task.pid.as_u64() != 0 {
                                    return AppAction::KillTask(task.pid.as_u64());
                                }
                            }
                        } else if layout.proc_list.contains(x, y) {
                            let rel_y = (y - (layout.proc_list.y + 1)).max(0) as u32;
                            let idx = self.proc_scroll + (rel_y / ROW_H) as usize;
                            if idx < ctx.tasks.len() {
                                self.selected_task_idx = Some(idx);
                            }
                        }
                    }
                    TaskManagerTab::KernelLog => {
                        if layout.latest_log_btn.contains(x, y) {
                            self.log_scroll_from_bottom = 0;
                        }
                    }
                    TaskManagerTab::Performance => {}
                }
            }
            InputEvent::MouseScroll { delta_y, .. } => match self.active_tab {
                TaskManagerTab::Processes => {
                    let max_s = ctx.tasks.len().saturating_sub(1);
                    if delta_y < 0 {
                        self.proc_scroll = (self.proc_scroll + 2).min(max_s);
                    } else if delta_y > 0 {
                        self.proc_scroll = self.proc_scroll.saturating_sub(2);
                    }
                }
                TaskManagerTab::KernelLog => {
                    let max_s = ctx.dmesg.len().saturating_sub(1);
                    if delta_y > 0 {
                        self.log_scroll_from_bottom = (self.log_scroll_from_bottom + 4).min(max_s);
                    } else if delta_y < 0 {
                        self.log_scroll_from_bottom = self.log_scroll_from_bottom.saturating_sub(4);
                    }
                }
                TaskManagerTab::Performance => {}
            },
            InputEvent::KeyDown { code, .. } => match self.active_tab {
                TaskManagerTab::Processes => match code {
                    KeyCode::ArrowDown => {
                        if !ctx.tasks.is_empty() {
                            let next = match self.selected_task_idx {
                                Some(i) => (i + 1).min(ctx.tasks.len() - 1),
                                None => 0,
                            };
                            self.selected_task_idx = Some(next);
                        }
                    }
                    KeyCode::ArrowUp => {
                        if !ctx.tasks.is_empty() {
                            let prev = match self.selected_task_idx {
                                Some(i) => i.saturating_sub(1),
                                None => 0,
                            };
                            self.selected_task_idx = Some(prev);
                        }
                    }
                    KeyCode::Delete => {
                        if let Some(task) = self.selected_task_idx.and_then(|i| ctx.tasks.get(i)) {
                            if task.pid.as_u64() != 0 {
                                return AppAction::KillTask(task.pid.as_u64());
                            }
                        }
                    }
                    _ => {}
                },
                TaskManagerTab::KernelLog => match code {
                    KeyCode::ArrowUp | KeyCode::PageUp => {
                        let max_s = ctx.dmesg.len().saturating_sub(1);
                        self.log_scroll_from_bottom = (self.log_scroll_from_bottom + 5).min(max_s);
                    }
                    KeyCode::ArrowDown | KeyCode::PageDown => {
                        self.log_scroll_from_bottom = self.log_scroll_from_bottom.saturating_sub(5);
                    }
                    KeyCode::End => {
                        self.log_scroll_from_bottom = 0;
                    }
                    _ => {}
                },
                TaskManagerTab::Performance => {}
            },
            _ => {}
        }
        AppAction::None
    }
}

struct TaskMgrLayout {
    tab_bar: Rect,
    tab_rects: [Rect; 3],
    page: Rect,
    proc_header: Rect,
    proc_list: Rect,
    end_task_btn: Rect,
    latest_log_btn: Rect,
    status: Rect,
}

fn draw_cpu_led_meter(canvas: &mut Canvas<'_>, rect: Rect, cpu_pct: u8, font: &FontRenderer<'_>) {
    if rect.w < 24 || rect.h < 40 {
        return;
    }
    canvas.fill_rounded_rect(rect, 3, 0xFF06_0E08);
    canvas.stroke_rounded_rect(rect, 3, 0xFF6C_849C);

    let pct_str = format!("{}%", cpu_pct);
    let (tw, th) = font.measure_str(13, &pct_str);
    let tx = rect.x + (rect.w as i32 - tw as i32) / 2;
    let ty = rect.bottom() - th as i32 - 5;
    canvas.draw_text_clipped(font, 13, rect.inset(2, 2), tx, ty, &pct_str, 0xFF38_FF68);

    // Classic Windows 7 horizontal LED bars stacked bottom-to-top
    let bar_area = Rect::from_ltrb(rect.x + 10, rect.y + 8, rect.right() - 10, ty - 4);
    if bar_area.h < 10 || bar_area.w < 8 {
        return;
    }
    let seg_pitch = 4u32;
    let seg_count = (bar_area.h / seg_pitch).max(1);
    let lit_count = (seg_count * (cpu_pct.min(100) as u32) + 50) / 100;
    for s in 0..seg_count {
        let sy = bar_area.bottom() - ((s + 1) * seg_pitch) as i32 + 1;
        let col = if s < lit_count {
            0xFF28_FF58
        } else {
            0xFF10_3A1E
        };
        canvas.fill_rect(Rect::new(bar_area.x, sy, bar_area.w, 2), col);
    }
}

fn draw_win7_cpu_graph(canvas: &mut Canvas<'_>, rect: Rect, history: &[u8], tick: u64) {
    if rect.w < 16 || rect.h < 24 {
        return;
    }
    canvas.fill_rounded_rect(rect, 3, 0xFF05_0D08);
    canvas.stroke_rounded_rect(rect, 3, 0xFF6C_849C);

    let inner = rect.inset(2, 2);
    if inner.is_empty() {
        return;
    }

    canvas.with_clip(inner, |c| {
        // Iconic Windows 7 emerald-green grid lines (scrolling horizontally with tick!)
        let grid_step_x = 14i32;
        let grid_step_y = (inner.h as i32 / 4).max(12);
        let phase = (tick % grid_step_x as u64) as i32;
        let mut gx = inner.right() - phase;
        while gx >= inner.x {
            c.fill_rect(Rect::new(gx, inner.y, 1, inner.h), 0xFF0E_4820);
            gx -= grid_step_x;
        }
        let mut gy = inner.y + grid_step_y;
        while gy < inner.bottom() {
            c.fill_rect(Rect::new(inner.x, gy, inner.w, 1), 0xFF0E_4820);
            gy += grid_step_y;
        }

        // Plot up to 60 samples right-aligned across the oscilloscope
        const SAMPLES: usize = 60;
        let mut buf = [0u8; SAMPLES];
        let take = history.len().min(SAMPLES);
        let src_start = history.len() - take;
        let dst_start = SAMPLES - take;
        for i in 0..take {
            buf[dst_start + i] = history[src_start + i].min(100);
        }

        let mut prev_pt: Option<(i32, i32)> = None;
        for (i, &val) in buf.iter().enumerate() {
            let px = inner.x + ((i as u32 * (inner.w.saturating_sub(1))) / (SAMPLES as u32 - 1)) as i32;
            let py = inner.bottom() - 1 - ((val as u32 * (inner.h.saturating_sub(2))) / 100) as i32;

            // Subtle translucent green fill column under the waveform
            let fill_h = (inner.bottom() - py).max(0) as u32;
            if fill_h > 0 {
                let step_w = (inner.w / (SAMPLES as u32 - 1)).max(2);
                c.fill_rect_alpha(Rect::new(px, py, step_w, fill_h), 0x3800_E044);
            }

            if let Some((x0, y0)) = prev_pt {
                c.draw_line(x0, y0, px, py, 0xFF2C_FF5C);
                c.draw_line(x0, y0.saturating_sub(1), px, py.saturating_sub(1), 0x802C_FF5C);
            }
            prev_pt = Some((px, py));
        }
    });
}

fn localized_task_state(state: TaskState, lang: Language) -> &'static str {
    match (state, lang) {
        (TaskState::Running, Language::Korean) => "실행 중",
        (TaskState::Ready, Language::Korean) => "준비됨",
        (TaskState::Blocked, Language::Korean) => "대기 중",
        (TaskState::Sleeping, Language::Korean) => "절전",
        (TaskState::Terminated, Language::Korean) => "종료됨",
        (s, Language::English) => s.as_str(),
    }
}

fn state_color(state: TaskState) -> u32 {
    match state {
        TaskState::Running => 0xFF14_7E42,
        TaskState::Ready => 0xFF1D_64A8,
        TaskState::Blocked | TaskState::Sleeping => 0xFF70_6A38,
        TaskState::Terminated => 0xFFA4_3238,
    }
}
