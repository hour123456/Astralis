//! Full multi-line Aero Notepad (`NotepadApp` — 메모장) with Korean 2-Beolsik Hangul IME,
//! VFS open/save (`Ctrl+S`), dirty indicator, line/column status bar, and `한/EN` toggle.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use aero_wm::{
    draw_aero_badge, draw_aero_button, draw_aero_separator, tr, Canvas, HangulIme, ImeMode, Rect,
    TextKey,
};
use astralis_abi::{InputEvent, KeyCode, Language};
use astralis_font::FontRenderer;
use astralis_fs::{split_parent_name, FileSystem, FsError, Vfs};

use crate::{AppAction, AppContext};

const LINE_HEIGHT_PX: u32 = 20;
const FONT_SIZE_PX: u16 = 14;
const DEFAULT_SAVE_PATH: &str = "/tmp/untitled.txt";

/// Multi-line text editor with integrated Korean 2-Beolsik Hangul IME and VFS persistence.
#[derive(Debug, Clone)]
pub struct NotepadApp {
    lines: Vec<String>,
    cursor_line: usize,
    /// Character (Unicode scalar) column index within `lines[cursor_line]`.
    cursor_col: usize,
    scroll_line: usize,
    file_path: Option<String>,
    dirty: bool,
    ime: HangulIme,
    status_msg: Option<NotepadStatus>,
    hover_btn: NotepadHover,
    prev_left: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NotepadStatus {
    Saved,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum NotepadHover {
    #[default]
    None,
    NewBtn,
    SaveBtn,
    ImeBadge,
}

impl Default for NotepadApp {
    fn default() -> Self {
        Self::new()
    }
}

impl NotepadApp {
    /// Creates an empty Notepad starting in Korean 2-Beolsik IME mode.
    pub fn new() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_line: 0,
            cursor_col: 0,
            scroll_line: 0,
            file_path: None,
            dirty: false,
            ime: HangulIme::with_mode(ImeMode::Hangul),
            status_msg: None,
            hover_btn: NotepadHover::None,
            prev_left: false,
        }
    }

    /// Opens a file from `vfs` into a new `NotepadApp` instance.
    pub fn from_file(path: &str, vfs: &mut Vfs) -> Self {
        let mut app = Self::new();
        let _ = app.open_file(path, vfs);
        app
    }

    /// Loads `path` from `vfs` into the editor buffer.
    pub fn open_file(&mut self, path: &str, vfs: &mut Vfs) -> Result<(), FsError> {
        self.ime.reset();
        let bytes = vfs.read_file(path)?;
        let content = String::from_utf8_lossy(&bytes);
        self.set_text(&content);
        self.file_path = Some(path.to_string());
        self.dirty = false;
        self.status_msg = None;
        Ok(())
    }

    /// Replaces the entire editor text buffer cleanly.
    pub fn set_text(&mut self, content: &str) {
        self.ime.reset();
        let normalized = content.replace("\r\n", "\n");
        let mut lines: Vec<String> = normalized.split('\n').map(String::from).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        self.lines = lines;
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.scroll_line = 0;
    }

    /// Sets the target VFS file path used by [`Self::save`] / `Ctrl+S`.
    pub fn set_file_path(&mut self, path: impl Into<String>) {
        self.file_path = Some(path.into());
    }

    /// Returns the currently open VFS file path, if any.
    pub fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }

    /// Returns `true` if the document has unsaved edits.
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns the active [`ImeMode`] (`Hangul` or `English`).
    pub const fn ime_mode(&self) -> ImeMode {
        self.ime.mode()
    }

    /// Explicitly sets the [`ImeMode`] (`Hangul` or `English`), committing any preedit char.
    pub fn set_ime_mode(&mut self, mode: ImeMode) {
        if let Some(ch) = self.ime.set_mode(mode) {
            self.insert_char(ch);
        }
    }

    /// Toggles between Korean 2-Beolsik and English input modes.
    pub fn toggle_ime_mode(&mut self) {
        if let Some(ch) = self.ime.toggle_mode() {
            self.insert_char(ch);
        }
    }

    /// Commits any in-progress Hangul preedit syllable into the document at the cursor.
    pub fn flush_ime(&mut self) {
        if let Some(ch) = self.ime.flush() {
            self.insert_char(ch);
        }
    }

    /// Returns the full document text including any active IME preedit character at the cursor.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if i == self.cursor_line {
                if let Some(pre) = self.ime.composing_char() {
                    let byte_idx = char_to_byte_idx(line, self.cursor_col);
                    out.push_str(&line[..byte_idx]);
                    out.push(pre);
                    out.push_str(&line[byte_idx..]);
                    continue;
                }
            }
            out.push_str(line);
        }
        out
    }

    /// Returns `(line_1based, col_1based)` of the current caret position.
    pub const fn cursor_position(&self) -> (usize, usize) {
        (self.cursor_line + 1, self.cursor_col + 1)
    }

    /// Flushes any active Hangul composition and writes the buffer back to `vfs`.
    pub fn save(&mut self, vfs: &mut Vfs) -> Result<String, FsError> {
        self.flush_ime();
        let target = self
            .file_path
            .clone()
            .unwrap_or_else(|| String::from(DEFAULT_SAVE_PATH));
        if let Ok((parent, _)) = split_parent_name(&target) {
            if parent != "/" {
                let _ = vfs.create_dir_all(&parent);
            }
        }
        let body = self.text();
        match vfs.write_file(&target, body.as_bytes()) {
            Ok(()) => {
                self.file_path = Some(target.clone());
                self.dirty = false;
                self.status_msg = Some(NotepadStatus::Saved);
                Ok(target)
            }
            Err(err) => {
                self.status_msg = Some(NotepadStatus::Error(format!("{}", err)));
                Err(err)
            }
        }
    }

    /// Resets the editor to a fresh blank document.
    pub fn clear_document(&mut self) {
        self.ime.reset();
        self.lines.clear();
        self.lines.push(String::new());
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.scroll_line = 0;
        self.file_path = None;
        self.dirty = false;
        self.status_msg = None;
    }

    /// Returns the window title including open filename and `*` dirty marker.
    pub fn window_title(&self, lang: Language) -> String {
        let name = self
            .file_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tr(lang, TextKey::NotepadUntitled));
        let star = if self.dirty { "*" } else { "" };
        format!("{}{} - {}", name, star, tr(lang, TextKey::AppNotepadTitle))
    }

    fn insert_char(&mut self, ch: char) {
        let line = &mut self.lines[self.cursor_line];
        let byte_idx = char_to_byte_idx(line, self.cursor_col);
        line.insert(byte_idx, ch);
        self.cursor_col += 1;
        self.dirty = true;
        self.status_msg = None;
    }

    fn insert_str(&mut self, s: &str) {
        for ch in s.chars() {
            if ch == '\n' {
                self.insert_newline();
            } else {
                self.insert_char(ch);
            }
        }
    }

    fn insert_newline(&mut self) {
        let byte_idx = char_to_byte_idx(&self.lines[self.cursor_line], self.cursor_col);
        let tail = self.lines[self.cursor_line].split_off(byte_idx);
        self.cursor_line += 1;
        self.lines.insert(self.cursor_line, tail);
        self.cursor_col = 0;
        self.dirty = true;
        self.status_msg = None;
    }

    fn delete_backward(&mut self) {
        if self.cursor_col > 0 {
            let line = &mut self.lines[self.cursor_line];
            let start = char_to_byte_idx(line, self.cursor_col - 1);
            let end = char_to_byte_idx(line, self.cursor_col);
            line.replace_range(start..end, "");
            self.cursor_col -= 1;
            self.dirty = true;
            self.status_msg = None;
        } else if self.cursor_line > 0 {
            let cur = self.lines.remove(self.cursor_line);
            self.cursor_line -= 1;
            self.cursor_col = self.lines[self.cursor_line].chars().count();
            self.lines[self.cursor_line].push_str(&cur);
            self.dirty = true;
            self.status_msg = None;
        }
    }

    fn delete_forward(&mut self) {
        let line_chars = self.lines[self.cursor_line].chars().count();
        if self.cursor_col < line_chars {
            let line = &mut self.lines[self.cursor_line];
            let start = char_to_byte_idx(line, self.cursor_col);
            let end = char_to_byte_idx(line, self.cursor_col + 1);
            line.replace_range(start..end, "");
            self.dirty = true;
            self.status_msg = None;
        } else if self.cursor_line + 1 < self.lines.len() {
            let next = self.lines.remove(self.cursor_line + 1);
            self.lines[self.cursor_line].push_str(&next);
            self.dirty = true;
            self.status_msg = None;
        }
    }

    fn ensure_cursor_visible(&mut self, visible_lines: usize) {
        let vis = visible_lines.max(1);
        if self.cursor_line < self.scroll_line {
            self.scroll_line = self.cursor_line;
        } else if self.cursor_line >= self.scroll_line + vis {
            self.scroll_line = self.cursor_line + 1 - vis;
        }
    }

    fn compute_layout(rect: Rect) -> NotepadLayout {
        let toolbar_h = 34u32;
        let status_h = 24u32;
        let toolbar = Rect::new(rect.x, rect.y, rect.w, toolbar_h.min(rect.h));
        let status = Rect::new(
            rect.x,
            rect.bottom() - status_h.min(rect.h) as i32,
            rect.w,
            status_h.min(rect.h),
        );
        let editor_y = toolbar.bottom();
        let editor_h = (status.y - editor_y).max(0) as u32;
        let editor = Rect::new(rect.x + 6, editor_y + 4, rect.w.saturating_sub(12), editor_h.saturating_sub(8));

        let new_btn = Rect::new(toolbar.x + 6, toolbar.y + 5, 76, 24);
        let save_btn = Rect::new(new_btn.right() + 6, toolbar.y + 5, 96, 24);
        let ime_badge = Rect::new(toolbar.right() - 56, toolbar.y + 6, 48, 22);
        let path_rect = Rect::from_ltrb(save_btn.right() + 10, toolbar.y + 4, ime_badge.x - 8, toolbar.bottom() - 4);

        NotepadLayout {
            toolbar,
            new_btn,
            save_btn,
            ime_badge,
            path_rect,
            editor,
            status,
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
        let layout = Self::compute_layout(rect);
        let lang = ctx.language;

        // Window client background
        canvas.fill_rect(rect, 0xFFF2_F6FB);

        // Top Aero toolbar
        canvas.fill_gradient_v(layout.toolbar, 0xFFF8_FBFF, 0xFFE2_ECF6);
        draw_aero_separator(canvas, layout.toolbar.x, layout.toolbar.bottom() - 1, layout.toolbar.w, false);

        draw_aero_button(
            canvas,
            layout.new_btn,
            tr(lang, TextKey::BtnNew),
            false,
            self.hover_btn == NotepadHover::NewBtn,
            false,
            false,
            font,
        );
        draw_aero_button(
            canvas,
            layout.save_btn,
            tr(lang, TextKey::BtnSave),
            self.dirty,
            self.hover_btn == NotepadHover::SaveBtn,
            false,
            false,
            font,
        );

        // Open file path pill + dirty '*' indicator
        let path_display = match &self.file_path {
            Some(p) => {
                if self.dirty {
                    format!("{}*", p)
                } else {
                    p.clone()
                }
            }
            None => {
                if self.dirty {
                    format!("{}*", tr(lang, TextKey::NotepadUntitled))
                } else {
                    tr(lang, TextKey::NotepadUntitled).to_string()
                }
            }
        };
        if !layout.path_rect.is_empty() {
            canvas.fill_rounded_rect(layout.path_rect, 3, 0xD8FF_FFFF);
            canvas.stroke_rounded_rect(layout.path_rect, 3, 0xFFB8_C8DC);
            let (_, th) = font.measure_str(12, &path_display);
            let ty = layout.path_rect.y + (layout.path_rect.h as i32 - th as i32) / 2;
            canvas.draw_text_clipped(
                font,
                12,
                layout.path_rect.inset(6, 1),
                layout.path_rect.x + 6,
                ty,
                &path_display,
                0xFF22_3852,
            );
        }

        // Clickable 한/EN IME toggle pill
        let (ime_label, ime_bg) = match self.ime.mode() {
            ImeMode::Hangul => ("한", 0xFF1F_7AD0),
            ImeMode::English => ("EN", 0xFF56_6B82),
        };
        draw_aero_badge(canvas, layout.ime_badge, ime_label, ime_bg, 0xFFFF_FFFF, font);

        // Multi-line crisp white paper editor canvas
        let ed = layout.editor;
        if !ed.is_empty() {
            canvas.fill_rounded_rect(ed, 3, 0xFFFF_FFFF);
            canvas.stroke_rounded_rect(ed, 3, if focused { 0xFF5E_96C8 } else { 0xFFB4_C2D2 });

            let inner = ed.inset(8, 6);
            let visible_lines = (inner.h / LINE_HEIGHT_PX).max(1) as usize;
            self.ensure_cursor_visible(visible_lines);

            let is_empty = self.lines.len() == 1
                && self.lines[0].is_empty()
                && self.ime.composing_char().is_none();

            if is_empty {
                canvas.draw_text_clipped(
                    font,
                    FONT_SIZE_PX,
                    inner,
                    inner.x,
                    inner.y,
                    tr(lang, TextKey::NotepadPlaceholder),
                    0xFF90_9EAE,
                );
            }

            let cursor_visible = focused && (ctx.tick / 30).is_multiple_of(2);
            let preedit = self.ime.composing_char();
            let (_, glyph_h) = font.measure_str(FONT_SIZE_PX, "Ag한");

            canvas.with_clip(inner, |c| {
                for row in 0..visible_lines {
                    let line_idx = self.scroll_line + row;
                    if line_idx >= self.lines.len() {
                        break;
                    }
                    let y = inner.y + (row as u32 * LINE_HEIGHT_PX) as i32;
                    let line = &self.lines[line_idx];

                    if line_idx == self.cursor_line {
                        let byte_idx = char_to_byte_idx(line, self.cursor_col);
                        let left_part = &line[..byte_idx];
                        let right_part = &line[byte_idx..];

                        let mut pen_x = inner.x;
                        if !left_part.is_empty() {
                            let (lw, _) = c.draw_text(font, FONT_SIZE_PX, pen_x, y, left_part, 0xFF14_1C28);
                            pen_x += lw as i32;
                        }

                        if let Some(pre) = preedit {
                            let mut buf = [0u8; 4];
                            let pre_str = pre.encode_utf8(&mut buf);
                            let (pw, _) = font.measure_str(FONT_SIZE_PX, pre_str);
                            let hl_w = pw.max(10);
                            c.fill_rect_alpha(
                                Rect::new(pen_x, y, hl_w, glyph_h.min(LINE_HEIGHT_PX)),
                                0x4C33_99FF,
                            );
                            c.draw_text(font, FONT_SIZE_PX, pen_x, y, pre_str, 0xFF0A_2448);
                            c.fill_rect(
                                Rect::new(pen_x, y + glyph_h.min(LINE_HEIGHT_PX) as i32 - 2, hl_w, 2),
                                0xFF1D_70C4,
                            );
                            pen_x += pw as i32;
                        }

                        if cursor_visible {
                            c.fill_rect(Rect::new(pen_x, y, 2, glyph_h.clamp(14, LINE_HEIGHT_PX)), 0xFF14_1C28);
                        }

                        if !right_part.is_empty() {
                            c.draw_text(font, FONT_SIZE_PX, pen_x, y, right_part, 0xFF14_1C28);
                        }
                    } else if !line.is_empty() {
                        c.draw_text(font, FONT_SIZE_PX, inner.x, y, line, 0xFF14_1C28);
                    }
                }
            });
        }

        // Bottom Aero status bar
        canvas.fill_gradient_v(layout.status, 0xFFE8_EFF7, 0xFFD9_E3F0);
        draw_aero_separator(canvas, layout.status.x, layout.status.y, layout.status.w, false);

        let left_status = match &self.status_msg {
            Some(NotepadStatus::Saved) => tr(lang, TextKey::NotepadSaved).to_string(),
            Some(NotepadStatus::Error(e)) => format!("{}: {}", tr(lang, TextKey::StatusError), e),
            None => tr(lang, TextKey::StatusReady).to_string(),
        };
        let ime_full = match self.ime.mode() {
            ImeMode::Hangul => tr(lang, TextKey::TaskbarImeKorean),
            ImeMode::English => tr(lang, TextKey::TaskbarImeEnglish),
        };
        let right_status = match lang {
            Language::Korean => format!(
                "줄 {}, 열 {}  |  UTF-8  |  {}",
                self.cursor_line + 1,
                self.cursor_col + 1,
                ime_full
            ),
            Language::English => format!(
                "Ln {}, Col {}  |  UTF-8  |  {}",
                self.cursor_line + 1,
                self.cursor_col + 1,
                ime_full
            ),
        };

        let (_, sh) = font.measure_str(12, &left_status);
        let sy = layout.status.y + (layout.status.h as i32 - sh as i32) / 2;
        let (rw, _) = font.measure_str(12, &right_status);
        let rx = (layout.status.right() - 8 - rw as i32).max(layout.status.x + layout.status.w as i32 / 2);

        canvas.draw_text_clipped(
            font,
            12,
            Rect::from_ltrb(layout.status.x + 8, layout.status.y, rx - 8, layout.status.bottom()),
            layout.status.x + 8,
            sy,
            &left_status,
            0xFF2A_3C52,
        );
        canvas.draw_text_clipped(
            font,
            12,
            Rect::from_ltrb(rx, layout.status.y, layout.status.right() - 6, layout.status.bottom()),
            rx,
            sy,
            &right_status,
            0xFF2A_3C52,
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
                self.hover_btn = if layout.new_btn.contains(x, y) {
                    NotepadHover::NewBtn
                } else if layout.save_btn.contains(x, y) {
                    NotepadHover::SaveBtn
                } else if layout.ime_badge.contains(x, y) {
                    NotepadHover::ImeBadge
                } else {
                    NotepadHover::None
                };
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let left_down = buttons.left && !self.prev_left;
                self.prev_left = buttons.left;
                if left_down {
                    if layout.new_btn.contains(x, y) {
                        self.clear_document();
                    } else if layout.save_btn.contains(x, y) {
                        let _ = self.save(ctx.vfs);
                    } else if layout.ime_badge.contains(x, y) {
                        self.toggle_ime_mode();
                    } else if layout.editor.contains(x, y) {
                        self.flush_ime();
                        let inner = layout.editor.inset(8, 6);
                        let rel_y = (y - inner.y).max(0) as u32;
                        let clicked_line = self.scroll_line + (rel_y / LINE_HEIGHT_PX) as usize;
                        self.cursor_line = clicked_line.min(self.lines.len().saturating_sub(1));
                        let rel_x = (x - inner.x).max(0) as usize;
                        let approx_col = rel_x / 8;
                        let max_col = self.lines[self.cursor_line].chars().count();
                        self.cursor_col = approx_col.min(max_col);
                    }
                }
            }
            InputEvent::MouseScroll { delta_y, .. } => {
                if delta_y < 0 {
                    let max_scroll = self.lines.len().saturating_sub(1);
                    self.scroll_line = (self.scroll_line + 3).min(max_scroll);
                } else if delta_y > 0 {
                    self.scroll_line = self.scroll_line.saturating_sub(3);
                }
            }
            InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            } => {
                if modifiers.ctrl {
                    match code {
                        KeyCode::S => {
                            let _ = self.save(ctx.vfs);
                            return AppAction::None;
                        }
                        KeyCode::N => {
                            self.clear_document();
                            return AppAction::None;
                        }
                        _ => {
                            self.flush_ime();
                            return AppAction::None;
                        }
                    }
                }

                match code {
                    KeyCode::HangulToggle => {
                        self.toggle_ime_mode();
                    }
                    KeyCode::Enter => {
                        self.flush_ime();
                        self.insert_newline();
                    }
                    KeyCode::Tab => {
                        self.flush_ime();
                        self.insert_str("    ");
                    }
                    KeyCode::Backspace => {
                        let out = self.ime.process_backspace();
                        if !out.committed.is_empty() {
                            self.insert_str(&out.committed);
                        }
                        if out.delete_backward {
                            self.delete_backward();
                        }
                    }
                    KeyCode::Delete => {
                        self.flush_ime();
                        self.delete_forward();
                    }
                    KeyCode::ArrowLeft => {
                        self.flush_ime();
                        if self.cursor_col > 0 {
                            self.cursor_col -= 1;
                        } else if self.cursor_line > 0 {
                            self.cursor_line -= 1;
                            self.cursor_col = self.lines[self.cursor_line].chars().count();
                        }
                    }
                    KeyCode::ArrowRight => {
                        self.flush_ime();
                        let len = self.lines[self.cursor_line].chars().count();
                        if self.cursor_col < len {
                            self.cursor_col += 1;
                        } else if self.cursor_line + 1 < self.lines.len() {
                            self.cursor_line += 1;
                            self.cursor_col = 0;
                        }
                    }
                    KeyCode::ArrowUp => {
                        self.flush_ime();
                        if self.cursor_line > 0 {
                            self.cursor_line -= 1;
                            let len = self.lines[self.cursor_line].chars().count();
                            self.cursor_col = self.cursor_col.min(len);
                        }
                    }
                    KeyCode::ArrowDown => {
                        self.flush_ime();
                        if self.cursor_line + 1 < self.lines.len() {
                            self.cursor_line += 1;
                            let len = self.lines[self.cursor_line].chars().count();
                            self.cursor_col = self.cursor_col.min(len);
                        }
                    }
                    KeyCode::Home => {
                        self.flush_ime();
                        self.cursor_col = 0;
                    }
                    KeyCode::End => {
                        self.flush_ime();
                        self.cursor_col = self.lines[self.cursor_line].chars().count();
                    }
                    KeyCode::PageUp => {
                        self.flush_ime();
                        self.cursor_line = self.cursor_line.saturating_sub(10);
                        let len = self.lines[self.cursor_line].chars().count();
                        self.cursor_col = self.cursor_col.min(len);
                    }
                    KeyCode::PageDown => {
                        self.flush_ime();
                        self.cursor_line = (self.cursor_line + 10).min(self.lines.len().saturating_sub(1));
                        let len = self.lines[self.cursor_line].chars().count();
                        self.cursor_col = self.cursor_col.min(len);
                    }
                    _ => {
                        let out = self.ime.process_key(code, ch, modifiers);
                        if !out.committed.is_empty() {
                            self.insert_str(&out.committed);
                        } else if self.ime.is_composing() {
                            self.dirty = true;
                            self.status_msg = None;
                        }
                    }
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

struct NotepadLayout {
    toolbar: Rect,
    new_btn: Rect,
    save_btn: Rect,
    ime_badge: Rect,
    path_rect: Rect,
    editor: Rect,
    status: Rect,
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_idx)
        .map(|(byte_i, _)| byte_i)
        .unwrap_or(s.len())
}
