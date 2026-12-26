//! Windows 7 Aero File Explorer (`FileExplorerApp` — 파일 탐색기).
//!
//! Features a Vista/7 navigation sidebar, clickable breadcrumb address bar, glossy Aero
//! toolbar (`Up`, `New Folder`, `New File`, `Delete`, `Refresh`), real VFS directory
//! listing (`DirEntry`), Computer view with drive space progress bars (`C:`, `B:`, `D:`),
//! and double-click navigation / Notepad launch (`AppAction::OpenFileInNotepad`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use aero_wm::{
    draw_aero_button, draw_aero_list_row, draw_aero_progress_bar, draw_aero_separator, tr,
    AeroPalette, Canvas, Rect, TextKey,
};
use astralis_abi::{InputEvent, KeyCode, Language};
use astralis_font::FontRenderer;
use astralis_fs::{normalize_path, split_parent_name, DirEntry, FileSystem, FsError, FsStats, Vfs};

use crate::util::{
    draw_icon_drive, draw_icon_file, draw_icon_folder, format_bytes, DoubleClickTracker,
};
use crate::{AppAction, AppContext};

const ROW_HEIGHT: u32 = 24;
const SIDEBAR_WIDTH: u32 = 166;
const DRIVE_CARD_HEIGHT: u32 = 58;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTarget {
    Computer,
    Root,
    Boot,
    Cdrom,
    Temp,
    Documents,
}

const SIDEBAR_ITEMS: [SidebarTarget; 6] = [
    SidebarTarget::Computer,
    SidebarTarget::Root,
    SidebarTarget::Boot,
    SidebarTarget::Cdrom,
    SidebarTarget::Temp,
    SidebarTarget::Documents,
];

impl SidebarTarget {
    fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Computer, Language::Korean) => "내 컴퓨터",
            (Self::Computer, Language::English) => "Computer",
            (Self::Root, Language::Korean) => "루트 (/)",
            (Self::Root, Language::English) => "Root (/)",
            (Self::Boot, Language::Korean) => "부트 (/boot)",
            (Self::Boot, Language::English) => "Boot (/boot)",
            (Self::Cdrom, Language::Korean) => "설치 미디어 (/cdrom)",
            (Self::Cdrom, Language::English) => "Install Media (/cdrom)",
            (Self::Temp, Language::Korean) => "임시 (/tmp)",
            (Self::Temp, Language::English) => "Temp (/tmp)",
            (Self::Documents, Language::Korean) => "문서",
            (Self::Documents, Language::English) => "Documents",
        }
    }
}

#[derive(Debug, Clone)]
struct DriveDisplay {
    letter: char,
    mount_point: String,
    label: String,
    fs_type: String,
    total_bytes: u64,
    used_bytes: u64,
    mounted: bool,
}

impl DriveDisplay {
    fn used_percent(&self) -> u8 {
        self.used_bytes
            .saturating_mul(100)
            .checked_div(self.total_bytes)
            .unwrap_or(0)
            .min(100) as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ToolbarHover {
    #[default]
    None,
    Up,
    NewFolder,
    NewFile,
    Delete,
    Refresh,
}

/// Windows 7 Aero File Explorer integrated with `astralis_fs::Vfs`.
#[derive(Debug, Clone)]
pub struct FileExplorerApp {
    current_path: String,
    computer_view: bool,
    entries: Vec<DirEntry>,
    drives: Vec<DriveDisplay>,
    root_stats: Option<FsStats>,
    selected_idx: Option<usize>,
    scroll_offset: usize,
    status_message: Option<String>,
    needs_refresh: bool,
    hover_toolbar: ToolbarHover,
    hover_sidebar: Option<usize>,
    hover_row: Option<usize>,
    prev_left: bool,
    dbl_click: DoubleClickTracker,
}

impl Default for FileExplorerApp {
    fn default() -> Self {
        Self::new()
    }
}

impl FileExplorerApp {
    pub fn new() -> Self {
        Self {
            current_path: String::from("/"),
            computer_view: false,
            entries: Vec::new(),
            drives: Vec::new(),
            root_stats: None,
            selected_idx: None,
            scroll_offset: 0,
            status_message: None,
            needs_refresh: true,
            hover_toolbar: ToolbarHover::None,
            hover_sidebar: None,
            hover_row: None,
            prev_left: false,
            dbl_click: DoubleClickTracker::new(),
        }
    }

    pub fn current_path(&self) -> &str {
        &self.current_path
    }

    pub const fn is_computer_view(&self) -> bool {
        self.computer_view
    }

    pub fn entries(&self) -> &[DirEntry] {
        &self.entries
    }

    pub const fn selected_index(&self) -> Option<usize> {
        self.selected_idx
    }

    /// Switches to the virtual Computer (`내 컴퓨터`) view showing mounted drives and space bars.
    pub fn open_computer_view(&mut self, vfs: &mut Vfs) {
        self.computer_view = true;
        self.selected_idx = None;
        self.scroll_offset = 0;
        self.status_message = None;
        self.dbl_click.reset();
        self.refresh(vfs);
    }

    /// Navigates to a VFS directory `path` and reloads its directory entries.
    pub fn navigate(&mut self, path: &str, vfs: &mut Vfs) {
        let norm = normalize_path(path).unwrap_or_else(|_| String::from("/"));
        self.computer_view = false;
        self.current_path = norm;
        self.selected_idx = None;
        self.scroll_offset = 0;
        self.status_message = None;
        self.dbl_click.reset();
        self.refresh(vfs);
    }

    /// Navigates up to the parent directory (or Computer view when already at `/`).
    pub fn go_up(&mut self, vfs: &mut Vfs) {
        if self.computer_view {
            return;
        }
        if self.current_path == "/" {
            self.open_computer_view(vfs);
            return;
        }
        if let Ok((parent, _)) = split_parent_name(&self.current_path) {
            self.navigate(&parent, vfs);
        } else {
            self.navigate("/", vfs);
        }
    }

    /// Refreshes the directory listing and filesystem drive statistics from `vfs`.
    pub fn refresh(&mut self, vfs: &mut Vfs) {
        self.needs_refresh = false;
        self.root_stats = vfs.fs_stats_for("/").ok();
        self.drives = collect_drives(vfs);

        if self.computer_view {
            self.entries.clear();
            return;
        }

        match vfs.read_dir(&self.current_path) {
            Ok(mut list) => {
                // Sort folders first, then case-insensitive alphabetical order.
                list.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                        .then_with(|| a.name.cmp(&b.name))
                });
                self.entries = list;
                if let Some(sel) = self.selected_idx {
                    if sel >= self.entries.len() {
                        self.selected_idx = self.entries.len().checked_sub(1);
                    }
                }
            }
            Err(err) => {
                self.entries.clear();
                self.selected_idx = None;
                self.status_message = Some(format!("{}", err));
            }
        }
    }

    /// Builds the canonical full VFS path of child `name` under `self.current_path`.
    pub fn child_path(&self, name: &str) -> String {
        if self.current_path == "/" {
            format!("/{}", name)
        } else {
            format!("{}/{}", self.current_path, name)
        }
    }

    /// Creates a new uniquely named folder inside the current directory.
    pub fn create_new_folder(&mut self, vfs: &mut Vfs) -> Result<String, FsError> {
        if self.computer_view {
            self.navigate("/", vfs);
        }
        for i in 1u32..=999 {
            let name = if i == 1 {
                String::from("NewFolder")
            } else {
                format!("NewFolder_{}", i)
            };
            let full = self.child_path(&name);
            if !vfs.exists(&full) {
                vfs.create_dir(&full)?;
                self.refresh(vfs);
                self.selected_idx = self.entries.iter().position(|e| e.name == name);
                self.status_message = Some(format!("+ {}", name));
                return Ok(full);
            }
        }
        Err(FsError::AlreadyExists)
    }

    /// Creates a new uniquely named empty text file inside the current directory.
    pub fn create_new_file(&mut self, vfs: &mut Vfs) -> Result<String, FsError> {
        if self.computer_view {
            self.navigate("/", vfs);
        }
        for i in 1u32..=999 {
            let name = if i == 1 {
                String::from("NewFile.txt")
            } else {
                format!("NewFile_{}.txt", i)
            };
            let full = self.child_path(&name);
            if !vfs.exists(&full) {
                vfs.write_file(&full, b"")?;
                self.refresh(vfs);
                self.selected_idx = self.entries.iter().position(|e| e.name == name);
                self.status_message = Some(format!("+ {}", name));
                return Ok(full);
            }
        }
        Err(FsError::AlreadyExists)
    }

    /// Deletes the currently selected file or empty directory from `vfs`.
    pub fn delete_selected(&mut self, vfs: &mut Vfs) -> Result<(), FsError> {
        if self.computer_view {
            return Err(FsError::PermissionDenied);
        }
        let Some(idx) = self.selected_idx else {
            return Err(FsError::NotFound);
        };
        let Some(entry) = self.entries.get(idx) else {
            return Err(FsError::NotFound);
        };
        let full = self.child_path(&entry.name);
        let name = entry.name.clone();
        match vfs.remove(&full) {
            Ok(()) => {
                self.status_message = Some(format!("- {}", name));
                self.refresh(vfs);
                Ok(())
            }
            Err(err) => {
                self.status_message = Some(format!("{}", err));
                Err(err)
            }
        }
    }

    /// Opens the currently selected item: navigates into directories/drives, or returns
    /// [`AppAction::OpenFileInNotepad`] for files!
    pub fn open_selected(&mut self, vfs: &mut Vfs) -> AppAction {
        let Some(idx) = self.selected_idx else {
            return AppAction::None;
        };
        if self.computer_view {
            if let Some(drive) = self.drives.get(idx).cloned() {
                if drive.mounted {
                    self.navigate(&drive.mount_point, vfs);
                }
            }
            return AppAction::None;
        }
        let Some(entry) = self.entries.get(idx).cloned() else {
            return AppAction::None;
        };
        let full = self.child_path(&entry.name);
        if entry.is_dir {
            self.navigate(&full, vfs);
            AppAction::None
        } else {
            AppAction::OpenFileInNotepad(full)
        }
    }

    fn navigate_documents(&mut self, vfs: &mut Vfs) {
        for candidate in [
            "/users/user/Documents",
            "/users/Documents",
            "/Documents",
            "/documents",
        ] {
            if vfs.stat(candidate).map(|e| e.is_dir).unwrap_or(false) {
                self.navigate(candidate, vfs);
                return;
            }
        }
        // Fallback: create or open /documents on root or /tmp if root is read-only
        if vfs.create_dir("/documents").is_ok() {
            self.navigate("/documents", vfs);
        } else if vfs.stat("/tmp").is_ok() {
            self.navigate("/tmp", vfs);
        } else {
            self.navigate("/", vfs);
        }
    }

    fn activate_sidebar(&mut self, target: SidebarTarget, vfs: &mut Vfs) {
        match target {
            SidebarTarget::Computer => self.open_computer_view(vfs),
            SidebarTarget::Root => self.navigate("/", vfs),
            SidebarTarget::Boot => self.navigate("/boot", vfs),
            SidebarTarget::Cdrom => self.navigate("/cdrom", vfs),
            SidebarTarget::Temp => self.navigate("/tmp", vfs),
            SidebarTarget::Documents => self.navigate_documents(vfs),
        }
    }

    fn compute_layout(rect: Rect) -> ExplorerLayout {
        let addr_h = 34u32;
        let toolbar_h = 32u32;
        let status_h = 26u32;

        let addr_bar = Rect::new(rect.x, rect.y, rect.w, addr_h.min(rect.h));
        let toolbar = Rect::new(rect.x, addr_bar.bottom(), rect.w, toolbar_h.min(rect.h));
        let status = Rect::new(
            rect.x,
            rect.bottom() - status_h.min(rect.h) as i32,
            rect.w,
            status_h.min(rect.h),
        );

        let body_y = toolbar.bottom();
        let body_h = (status.y - body_y).max(0) as u32;
        let side_w = SIDEBAR_WIDTH.min(rect.w / 3);
        let sidebar = Rect::new(rect.x, body_y, side_w, body_h);
        let main_pane = Rect::new(sidebar.right(), body_y, rect.w.saturating_sub(side_w), body_h);

        let up_btn = Rect::new(addr_bar.x + 6, addr_bar.y + 5, 76, 24);
        let breadcrumb = Rect::from_ltrb(
            up_btn.right() + 6,
            addr_bar.y + 5,
            addr_bar.right() - 8,
            addr_bar.bottom() - 5,
        );

        let new_folder_btn = Rect::new(toolbar.x + 8, toolbar.y + 4, 92, 24);
        let new_file_btn = Rect::new(new_folder_btn.right() + 6, toolbar.y + 4, 92, 24);
        let delete_btn = Rect::new(new_file_btn.right() + 6, toolbar.y + 4, 72, 24);
        let refresh_btn = Rect::new(delete_btn.right() + 6, toolbar.y + 4, 84, 24);

        let col_header = Rect::new(main_pane.x, main_pane.y, main_pane.w, 24);
        let list_area = Rect::new(
            main_pane.x,
            col_header.bottom(),
            main_pane.w,
            main_pane.h.saturating_sub(col_header.h),
        );

        ExplorerLayout {
            addr_bar,
            up_btn,
            breadcrumb,
            toolbar,
            new_folder_btn,
            new_file_btn,
            delete_btn,
            refresh_btn,
            sidebar,
            main_pane,
            col_header,
            list_area,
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
        if self.needs_refresh {
            self.refresh(ctx.vfs);
        }

        let layout = Self::compute_layout(rect);
        let lang = ctx.language;
        let palette = AeroPalette::from_theme(ctx.theme);

        canvas.fill_rect(rect, 0xFFFF_FFFF);

        // 1. Address bar (Aero sky-glass header strip + recessed breadcrumb box)
        canvas.fill_gradient_v(layout.addr_bar, 0xFFF2_F7FC, 0xFFD9_E8F6);
        draw_aero_separator(canvas, layout.addr_bar.x, layout.addr_bar.bottom() - 1, layout.addr_bar.w, false);

        draw_aero_button(
            canvas,
            layout.up_btn,
            tr(lang, TextKey::ExplorerUp),
            false,
            self.hover_toolbar == ToolbarHover::Up,
            false,
            self.computer_view,
            font,
        );

        // Breadcrumb bar
        let bc = layout.breadcrumb;
        if !bc.is_empty() {
            canvas.fill_rounded_rect(bc, 3, 0xF8FF_FFFF);
            canvas.stroke_rounded_rect(bc, 3, 0xFF8C_A8C8);
            draw_icon_folder(canvas, bc.x + 5, bc.y + (bc.h as i32 - 16) / 2);

            let crumbs = self.breadcrumb_segments(lang);
            let mut cx = bc.x + 26;
            let (_, th) = font.measure_str(13, "Ag한");
            let ty = bc.y + (bc.h as i32 - th as i32) / 2;
            canvas.with_clip(bc.inset(4, 1), |c| {
                for (i, (label, _)) in crumbs.iter().enumerate() {
                    if i > 0 {
                        let (sw, _) = c.draw_text(font, 13, cx, ty, " > ", 0xFF70_849B);
                        cx += sw as i32;
                    }
                    let (lw, _) = c.draw_text(font, 13, cx, ty, label, 0xFF14_263C);
                    cx += lw as i32;
                }
            });
        }

        // 2. Windows 7 Aero command toolbar
        canvas.fill_gradient_v(layout.toolbar, 0xFFF5_F9FE, 0xFFE3_EEF9);
        draw_aero_separator(canvas, layout.toolbar.x, layout.toolbar.bottom() - 1, layout.toolbar.w, false);

        draw_aero_button(
            canvas,
            layout.new_folder_btn,
            tr(lang, TextKey::ExplorerNewFolder),
            false,
            self.hover_toolbar == ToolbarHover::NewFolder,
            false,
            false,
            font,
        );
        draw_aero_button(
            canvas,
            layout.new_file_btn,
            tr(lang, TextKey::ExplorerNewFile),
            false,
            self.hover_toolbar == ToolbarHover::NewFile,
            false,
            false,
            font,
        );
        draw_aero_button(
            canvas,
            layout.delete_btn,
            tr(lang, TextKey::BtnDelete),
            false,
            self.hover_toolbar == ToolbarHover::Delete,
            false,
            self.computer_view || self.selected_idx.is_none(),
            font,
        );
        draw_aero_button(
            canvas,
            layout.refresh_btn,
            tr(lang, TextKey::BtnRefresh),
            false,
            self.hover_toolbar == ToolbarHover::Refresh,
            false,
            false,
            font,
        );

        // 3. Left Aero Navigation Sidebar
        canvas.fill_gradient_v(layout.sidebar, 0xFFF2_F7FC, 0xFFE6_F0FA);
        draw_aero_separator(
            canvas,
            layout.sidebar.right() - 1,
            layout.sidebar.y,
            layout.sidebar.h,
            true,
        );

        for (i, target) in SIDEBAR_ITEMS.iter().enumerate() {
            let row = Rect::new(
                layout.sidebar.x + 6,
                layout.sidebar.y + 8 + (i as u32 * 28) as i32,
                layout.sidebar.w.saturating_sub(13),
                24,
            );
            let active = self.is_sidebar_active(*target);
            let hovered = self.hover_sidebar == Some(i);
            draw_aero_list_row(canvas, row, "", None, active, hovered, font);

            let iy = row.y + (row.h as i32 - 16) / 2;
            match target {
                SidebarTarget::Computer => draw_icon_drive(canvas, row.x + 5, iy, palette.accent),
                _ => draw_icon_folder(canvas, row.x + 5, iy),
            }
            let lbl = target.label(lang);
            let (_, th) = font.measure_str(13, lbl);
            let ty = row.y + (row.h as i32 - th as i32) / 2;
            canvas.draw_text_clipped(
                font,
                13,
                Rect::from_ltrb(row.x + 25, row.y, row.right() - 4, row.bottom()),
                row.x + 25,
                ty,
                lbl,
                if active { 0xFF0A_2442 } else { 0xFF1A_2838 },
            );
        }

        // 4. Right Main Content Pane (Computer Drives OR Directory Listing)
        canvas.fill_rect(layout.main_pane, 0xFFFF_FFFF);
        if self.computer_view {
            self.render_computer_view(canvas, layout.main_pane, font, lang, ctx.tick, palette.accent);
        } else {
            self.render_directory_view(canvas, layout.col_header, layout.list_area, font, lang);
        }

        // 5. Bottom Status Bar with compact drive usage progress bar
        canvas.fill_gradient_v(layout.status, 0xFFEC_F3FB, 0xFFDC_E7F4);
        draw_aero_separator(canvas, layout.status.x, layout.status.y, layout.status.w, false);

        let left_text = if let Some(msg) = &self.status_message {
            msg.clone()
        } else if self.computer_view {
            match lang {
                Language::Korean => format!("드라이브 {}개", self.drives.len()),
                Language::English => format!("{} drives", self.drives.len()),
            }
        } else {
            format!("{} {}", self.entries.len(), tr(lang, TextKey::ExplorerItemsCount))
        };
        let (_, sh) = font.measure_str(12, &left_text);
        let sy = layout.status.y + (layout.status.h as i32 - sh as i32) / 2;
        canvas.draw_text_clipped(
            font,
            12,
            Rect::new(layout.status.x + 8, layout.status.y, layout.status.w / 2, layout.status.h),
            layout.status.x + 8,
            sy,
            &left_text,
            0xFF24_3850,
        );

        if let Some(stats) = &self.root_stats {
            let pct = stats
                .used_bytes
                .saturating_mul(100)
                .checked_div(stats.total_bytes)
                .unwrap_or(0)
                .min(100) as u8;
            let bar_w = 96u32.min(layout.status.w / 4);
            let bar_rect = Rect::new(
                layout.status.right() - bar_w as i32 - 8,
                layout.status.y + 6,
                bar_w,
                14,
            );
            draw_aero_progress_bar(canvas, bar_rect, pct, ctx.tick as u32);
            let cap = format!(
                "C: {} / {}",
                format_bytes(stats.used_bytes),
                format_bytes(stats.total_bytes)
            );
            let (cw, _) = font.measure_str(12, &cap);
            let cx = (bar_rect.x - 8 - cw as i32).max(layout.status.x + layout.status.w as i32 / 3);
            canvas.draw_text_clipped(
                font,
                12,
                Rect::from_ltrb(cx, layout.status.y, bar_rect.x - 6, layout.status.bottom()),
                cx,
                sy,
                &cap,
                0xFF34_4A62,
            );
        }
    }

    fn render_computer_view(
        &self,
        canvas: &mut Canvas<'_>,
        area: Rect,
        font: &FontRenderer<'_>,
        lang: Language,
        tick: u64,
        accent: u32,
    ) {
        let heading = match lang {
            Language::Korean => "하드 디스크 드라이브 및 이동식 저장소",
            Language::English => "Hard Disk Drives & Mounted Volumes",
        };
        canvas.draw_text_clipped(font, 14, area.inset(12, 8), area.x + 12, area.y + 10, heading, 0xFF0E_4A8A);
        draw_aero_separator(canvas, area.x + 12, area.y + 30, area.w.saturating_sub(24), false);

        let start_y = area.y + 38;
        let card_w = area.w.saturating_sub(24);
        canvas.with_clip(area, |c| {
            for (i, drv) in self.drives.iter().enumerate() {
                let card = Rect::new(
                    area.x + 12,
                    start_y + (i as u32 * (DRIVE_CARD_HEIGHT + 8)) as i32,
                    card_w,
                    DRIVE_CARD_HEIGHT,
                );
                if card.y >= area.bottom() {
                    break;
                }
                let selected = self.selected_idx == Some(i);
                let hovered = self.hover_row == Some(i);
                draw_aero_list_row(c, card, "", None, selected, hovered, font);

                draw_icon_drive(c, card.x + 10, card.y + 12, accent);
                let title = format!("{}: {} ({})", drv.letter, drv.label, drv.mount_point);
                c.draw_text_clipped(
                    font,
                    14,
                    Rect::from_ltrb(card.x + 34, card.y + 6, card.right() - 10, card.y + 26),
                    card.x + 34,
                    card.y + 7,
                    &title,
                    0xFF10_2438,
                );

                let bar_w = card.w.saturating_sub(48).min(240);
                let bar = Rect::new(card.x + 34, card.y + 27, bar_w, 13);
                draw_aero_progress_bar(c, bar, drv.used_percent(), tick as u32);

                let detail = if drv.mounted {
                    match lang {
                        Language::Korean => format!(
                            "{} | 사용 {} / 전체 {}",
                            drv.fs_type,
                            format_bytes(drv.used_bytes),
                            format_bytes(drv.total_bytes)
                        ),
                        Language::English => format!(
                            "{} | {} used of {}",
                            drv.fs_type,
                            format_bytes(drv.used_bytes),
                            format_bytes(drv.total_bytes)
                        ),
                    }
                } else {
                    match lang {
                        Language::Korean => format!("{} (마운트되지 않음)", drv.fs_type),
                        Language::English => format!("{} (Not mounted)", drv.fs_type),
                    }
                };
                c.draw_text_clipped(
                    font,
                    12,
                    Rect::from_ltrb(card.x + 34, card.y + 42, card.right() - 10, card.bottom() - 2),
                    card.x + 34,
                    card.y + 42,
                    &detail,
                    0xFF52_6478,
                );
            }
        });
    }

    fn render_directory_view(
        &self,
        canvas: &mut Canvas<'_>,
        header: Rect,
        list_area: Rect,
        font: &FontRenderer<'_>,
        lang: Language,
    ) {
        // Column header strip
        canvas.fill_gradient_v(header, 0xFFFA_FCFF, 0xFFE8_EFF7);
        draw_aero_separator(canvas, header.x, header.bottom() - 1, header.w, false);

        let name_col_w = (header.w * 54 / 100).max(120);
        let type_col_w = (header.w * 24 / 100).max(72);
        let col_name_x = header.x + 28;
        let col_type_x = header.x + name_col_w as i32;
        let col_size_x = col_type_x + type_col_w as i32;

        let (_, hh) = font.measure_str(12, "Ag한");
        let hy = header.y + (header.h as i32 - hh as i32) / 2;
        canvas.draw_text_clipped(
            font,
            12,
            header,
            col_name_x,
            hy,
            tr(lang, TextKey::ExplorerColName),
            0xFF3A_4E66,
        );
        canvas.draw_text_clipped(
            font,
            12,
            header,
            col_type_x,
            hy,
            tr(lang, TextKey::ExplorerColType),
            0xFF3A_4E66,
        );
        canvas.draw_text_clipped(
            font,
            12,
            header,
            col_size_x,
            hy,
            tr(lang, TextKey::ExplorerColSize),
            0xFF3A_4E66,
        );

        if self.entries.is_empty() {
            let empty_msg = tr(lang, TextKey::ExplorerEmptyFolder);
            canvas.draw_text_clipped(
                font,
                14,
                list_area.inset(16, 16),
                list_area.x + 16,
                list_area.y + 16,
                empty_msg,
                0xFF70_8296,
            );
            return;
        }

        let visible_rows = (list_area.h / ROW_HEIGHT).max(1) as usize;
        let (_, th) = font.measure_str(13, "Ag한");

        canvas.with_clip(list_area, |c| {
            for vis_i in 0..visible_rows {
                let idx = self.scroll_offset + vis_i;
                if idx >= self.entries.len() {
                    break;
                }
                let entry = &self.entries[idx];
                let row = Rect::new(
                    list_area.x + 4,
                    list_area.y + 2 + (vis_i as u32 * ROW_HEIGHT) as i32,
                    list_area.w.saturating_sub(8),
                    ROW_HEIGHT - 2,
                );
                let selected = self.selected_idx == Some(idx);
                let hovered = self.hover_row == Some(idx);
                draw_aero_list_row(c, row, "", None, selected, hovered, font);

                let iy = row.y + (row.h as i32 - 16) / 2;
                if entry.is_dir {
                    draw_icon_folder(c, row.x + 4, iy);
                } else {
                    draw_icon_file(c, row.x + 4, iy);
                }

                let ty = row.y + (row.h as i32 - th as i32) / 2;
                let fg = if selected { 0xFF0A_2442 } else { 0xFF14_1C28 };
                c.draw_text_clipped(
                    font,
                    13,
                    Rect::from_ltrb(col_name_x, row.y, col_type_x - 6, row.bottom()),
                    col_name_x,
                    ty,
                    &entry.name,
                    fg,
                );
                let kind_str = if entry.is_dir {
                    tr(lang, TextKey::ExplorerTypeFolder)
                } else {
                    tr(lang, TextKey::ExplorerTypeFile)
                };
                c.draw_text_clipped(
                    font,
                    12,
                    Rect::from_ltrb(col_type_x, row.y, col_size_x - 6, row.bottom()),
                    col_type_x,
                    ty + 1,
                    kind_str,
                    0xFF52_6478,
                );
                if !entry.is_dir {
                    let size_str = format_bytes(entry.size);
                    c.draw_text_clipped(
                        font,
                        12,
                        Rect::from_ltrb(col_size_x, row.y, row.right() - 6, row.bottom()),
                        col_size_x,
                        ty + 1,
                        &size_str,
                        0xFF52_6478,
                    );
                }
            }
        });
    }

    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        ctx: &mut AppContext<'_>,
    ) -> AppAction {
        if self.needs_refresh {
            self.refresh(ctx.vfs);
        }
        let layout = Self::compute_layout(rect);

        match event {
            InputEvent::MouseMove { x, y, .. } => {
                self.hover_toolbar = hit_toolbar(&layout, x, y);
                self.hover_sidebar = hit_sidebar(&layout, x, y);
                self.hover_row = self.hit_main_item(&layout, x, y);
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let left_down = buttons.left && !self.prev_left;
                self.prev_left = buttons.left;
                self.hover_toolbar = hit_toolbar(&layout, x, y);
                self.hover_sidebar = hit_sidebar(&layout, x, y);
                self.hover_row = self.hit_main_item(&layout, x, y);

                if !left_down {
                    return AppAction::None;
                }

                // Toolbar / Up buttons
                match hit_toolbar(&layout, x, y) {
                    ToolbarHover::Up => {
                        self.go_up(ctx.vfs);
                        return AppAction::None;
                    }
                    ToolbarHover::NewFolder => {
                        let _ = self.create_new_folder(ctx.vfs);
                        return AppAction::None;
                    }
                    ToolbarHover::NewFile => {
                        let _ = self.create_new_file(ctx.vfs);
                        return AppAction::None;
                    }
                    ToolbarHover::Delete => {
                        let _ = self.delete_selected(ctx.vfs);
                        return AppAction::None;
                    }
                    ToolbarHover::Refresh => {
                        self.refresh(ctx.vfs);
                        return AppAction::None;
                    }
                    ToolbarHover::None => {}
                }

                // Sidebar clicks
                if let Some(side_idx) = hit_sidebar(&layout, x, y) {
                    if let Some(&target) = SIDEBAR_ITEMS.get(side_idx) {
                        self.activate_sidebar(target, ctx.vfs);
                    }
                    return AppAction::None;
                }

                // Breadcrumb bar click -> jump to root or Computer
                if layout.breadcrumb.contains(x, y) {
                    if x < layout.breadcrumb.x + 88 {
                        self.open_computer_view(ctx.vfs);
                    } else if !self.computer_view && self.current_path != "/" {
                        self.go_up(ctx.vfs);
                    }
                    return AppAction::None;
                }

                // Main list / drive cards click & double-click
                if let Some(item_idx) = self.hit_main_item(&layout, x, y) {
                    self.selected_idx = Some(item_idx);
                    if self.dbl_click.register(item_idx, ctx.tick) {
                        return self.open_selected(ctx.vfs);
                    }
                } else if layout.main_pane.contains(x, y) {
                    self.selected_idx = None;
                    self.dbl_click.reset();
                }
            }
            InputEvent::MouseScroll { delta_y, .. } => {
                if !self.computer_view && !self.entries.is_empty() {
                    let max_scroll = self.entries.len().saturating_sub(1);
                    if delta_y < 0 {
                        self.scroll_offset = (self.scroll_offset + 3).min(max_scroll);
                    } else if delta_y > 0 {
                        self.scroll_offset = self.scroll_offset.saturating_sub(3);
                    }
                }
            }
            InputEvent::KeyDown { code, .. } => {
                let count = if self.computer_view {
                    self.drives.len()
                } else {
                    self.entries.len()
                };
                match code {
                    KeyCode::ArrowDown => {
                        if count > 0 {
                            let next = match self.selected_idx {
                                Some(i) => (i + 1).min(count - 1),
                                None => 0,
                            };
                            self.selected_idx = Some(next);
                        }
                    }
                    KeyCode::ArrowUp => {
                        if count > 0 {
                            let prev = match self.selected_idx {
                                Some(i) => i.saturating_sub(1),
                                None => 0,
                            };
                            self.selected_idx = Some(prev);
                        }
                    }
                    KeyCode::Enter => {
                        return self.open_selected(ctx.vfs);
                    }
                    KeyCode::Backspace => {
                        self.go_up(ctx.vfs);
                    }
                    KeyCode::Delete => {
                        let _ = self.delete_selected(ctx.vfs);
                    }
                    KeyCode::F5 => {
                        self.refresh(ctx.vfs);
                    }
                    _ => {}
                }
            }
            _ => {}
        }

        AppAction::None
    }

    fn is_sidebar_active(&self, target: SidebarTarget) -> bool {
        if self.computer_view {
            return target == SidebarTarget::Computer;
        }
        match target {
            SidebarTarget::Computer => false,
            SidebarTarget::Root => self.current_path == "/",
            SidebarTarget::Boot => self.current_path == "/boot" || self.current_path.starts_with("/boot/"),
            SidebarTarget::Cdrom => self.current_path == "/cdrom" || self.current_path.starts_with("/cdrom/"),
            SidebarTarget::Temp => self.current_path == "/tmp" || self.current_path.starts_with("/tmp/"),
            SidebarTarget::Documents => {
                self.current_path.ends_with("/Documents") || self.current_path == "/documents"
            }
        }
    }

    fn breadcrumb_segments(&self, lang: Language) -> Vec<(String, String)> {
        let mut out = Vec::new();
        out.push((
            SidebarTarget::Computer.label(lang).to_string(),
            String::new(),
        ));
        if self.computer_view {
            return out;
        }
        out.push((String::from("/"), String::from("/")));
        if self.current_path != "/" {
            let mut acc = String::new();
            for part in self.current_path[1..].split('/') {
                if !part.is_empty() {
                    acc.push('/');
                    acc.push_str(part);
                    out.push((part.to_string(), acc.clone()));
                }
            }
        }
        out
    }

    fn hit_main_item(&self, layout: &ExplorerLayout, x: i32, y: i32) -> Option<usize> {
        if self.computer_view {
            let start_y = layout.main_pane.y + 38;
            let card_w = layout.main_pane.w.saturating_sub(24);
            for i in 0..self.drives.len() {
                let card = Rect::new(
                    layout.main_pane.x + 12,
                    start_y + (i as u32 * (DRIVE_CARD_HEIGHT + 8)) as i32,
                    card_w,
                    DRIVE_CARD_HEIGHT,
                );
                if card.contains(x, y) {
                    return Some(i);
                }
            }
            None
        } else {
            if !layout.list_area.contains(x, y) {
                return None;
            }
            let rel_y = y - (layout.list_area.y + 2);
            if rel_y < 0 {
                return None;
            }
            let vis_i = (rel_y as u32 / ROW_HEIGHT) as usize;
            let idx = self.scroll_offset + vis_i;
            if idx < self.entries.len() {
                Some(idx)
            } else {
                None
            }
        }
    }
}

struct ExplorerLayout {
    addr_bar: Rect,
    up_btn: Rect,
    breadcrumb: Rect,
    toolbar: Rect,
    new_folder_btn: Rect,
    new_file_btn: Rect,
    delete_btn: Rect,
    refresh_btn: Rect,
    sidebar: Rect,
    main_pane: Rect,
    col_header: Rect,
    list_area: Rect,
    status: Rect,
}

fn hit_toolbar(layout: &ExplorerLayout, x: i32, y: i32) -> ToolbarHover {
    if layout.up_btn.contains(x, y) {
        ToolbarHover::Up
    } else if layout.new_folder_btn.contains(x, y) {
        ToolbarHover::NewFolder
    } else if layout.new_file_btn.contains(x, y) {
        ToolbarHover::NewFile
    } else if layout.delete_btn.contains(x, y) {
        ToolbarHover::Delete
    } else if layout.refresh_btn.contains(x, y) {
        ToolbarHover::Refresh
    } else {
        ToolbarHover::None
    }
}

fn hit_sidebar(layout: &ExplorerLayout, x: i32, y: i32) -> Option<usize> {
    if !layout.sidebar.contains(x, y) {
        return None;
    }
    for i in 0..SIDEBAR_ITEMS.len() {
        let row = Rect::new(
            layout.sidebar.x + 6,
            layout.sidebar.y + 8 + (i as u32 * 28) as i32,
            layout.sidebar.w.saturating_sub(13),
            24,
        );
        if row.contains(x, y) {
            return Some(i);
        }
    }
    None
}

fn collect_drives(vfs: &mut Vfs) -> Vec<DriveDisplay> {
    let mut drives = Vec::new();
    let canonical = [
        ('C', "/", "AstralisFS", "AstralisFS"),
        ('B', "/boot", "FAT32 ESP", "FAT32"),
        ('D', "/cdrom", "CD-ROM", "ISO-9660"),
    ];
    for &(letter, mp, default_label, default_fs) in &canonical {
        match vfs.fs_stats_for(mp) {
            Ok(stats) => {
                // Verify mount actually matches this mount point (don't alias `/` onto `/boot` when unmounted).
                let mps = vfs.mount_points();
                let actually_mounted = mp == "/" || mps.iter().any(|m| m == mp);
                if actually_mounted {
                    drives.push(DriveDisplay {
                        letter,
                        mount_point: mp.to_string(),
                        label: if stats.label.is_empty() {
                            default_label.to_string()
                        } else {
                            stats.label
                        },
                        fs_type: if stats.fs_type.is_empty() {
                            default_fs.to_string()
                        } else {
                            stats.fs_type
                        },
                        total_bytes: stats.total_bytes,
                        used_bytes: stats.used_bytes,
                        mounted: true,
                    });
                } else {
                    drives.push(DriveDisplay {
                        letter,
                        mount_point: mp.to_string(),
                        label: default_label.to_string(),
                        fs_type: default_fs.to_string(),
                        total_bytes: 0,
                        used_bytes: 0,
                        mounted: false,
                    });
                }
            }
            Err(_) => {
                drives.push(DriveDisplay {
                    letter,
                    mount_point: mp.to_string(),
                    label: default_label.to_string(),
                    fs_type: default_fs.to_string(),
                    total_bytes: 0,
                    used_bytes: 0,
                    mounted: false,
                });
            }
        }
    }
    if vfs.mount_points().iter().any(|m| m == "/tmp") {
        if let Ok(stats) = vfs.fs_stats_for("/tmp") {
            drives.push(DriveDisplay {
                letter: 'T',
                mount_point: String::from("/tmp"),
                label: if stats.label.is_empty() {
                    String::from("Temp RAM")
                } else {
                    stats.label
                },
                fs_type: stats.fs_type,
                total_bytes: stats.total_bytes,
                used_bytes: stats.used_bytes,
                mounted: true,
            });
        }
    }
    drives
}
