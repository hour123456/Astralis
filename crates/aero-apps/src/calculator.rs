//! Authentic Windows 7 Aero glossy Calculator (`CalculatorApp` — 계산기).
//!
//! Uses exact pure-integer 9-decimal-place fixed-point (`i128`, scale `10^9`) arithmetic
//! so bare-metal `x86_64-unknown-none` builds have zero floating-point / `libm` dependency
//! and exact decimal results (`125 + 375 = 500`, `144 / 12 = 12`, `0.1 + 0.2 = 0.3`).

use alloc::format;
use alloc::string::{String, ToString};

use aero_wm::{tr, Canvas, Rect, TextKey};
use astralis_abi::{InputEvent, KeyCode, Language};
use astralis_font::FontRenderer;

use crate::{AppAction, AppContext};

/// Fixed-point decimal scaling factor (`10^9`, 9 fractional digits).
const SCALE: i128 = 1_000_000_000;
const FRAC_DIGITS: usize = 9;
const MAX_INPUT_LEN: usize = 16;

/// Supported binary arithmetic operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcOp {
    Add,
    Sub,
    Mul,
    Div,
}

impl CalcOp {
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "×",
            Self::Div => "÷",
        }
    }
}

/// Calculator error conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcError {
    DivZero,
    Overflow,
}

/// Logical keys on the 4x5 Windows 7 Aero calculator keypad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalcKey {
    Clear,
    ClearEntry,
    Backspace,
    Op(CalcOp),
    Digit(u8),
    Dot,
    Negate,
    Equals,
}

impl CalcKey {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clear => "C",
            Self::ClearEntry => "CE",
            Self::Backspace => "⌫",
            Self::Op(CalcOp::Div) => "÷",
            Self::Op(CalcOp::Mul) => "×",
            Self::Op(CalcOp::Sub) => "-",
            Self::Op(CalcOp::Add) => "+",
            Self::Digit(0) => "0",
            Self::Digit(1) => "1",
            Self::Digit(2) => "2",
            Self::Digit(3) => "3",
            Self::Digit(4) => "4",
            Self::Digit(5) => "5",
            Self::Digit(6) => "6",
            Self::Digit(7) => "7",
            Self::Digit(8) => "8",
            Self::Digit(9) => "9",
            Self::Digit(_) => "0",
            Self::Dot => ".",
            Self::Negate => "±",
            Self::Equals => "=",
        }
    }

    pub const fn is_digit_or_dot(self) -> bool {
        matches!(self, Self::Digit(_) | Self::Dot)
    }
}

/// Canonical 4x5 keypad layout matching Windows 7 Aero Calculator.
const KEYPAD: [[CalcKey; 4]; 5] = [
    [
        CalcKey::Clear,
        CalcKey::ClearEntry,
        CalcKey::Backspace,
        CalcKey::Op(CalcOp::Div),
    ],
    [
        CalcKey::Digit(7),
        CalcKey::Digit(8),
        CalcKey::Digit(9),
        CalcKey::Op(CalcOp::Mul),
    ],
    [
        CalcKey::Digit(4),
        CalcKey::Digit(5),
        CalcKey::Digit(6),
        CalcKey::Op(CalcOp::Sub),
    ],
    [
        CalcKey::Digit(1),
        CalcKey::Digit(2),
        CalcKey::Digit(3),
        CalcKey::Op(CalcOp::Add),
    ],
    [
        CalcKey::Negate,
        CalcKey::Digit(0),
        CalcKey::Dot,
        CalcKey::Equals,
    ],
];

/// Windows 7 Aero glossy Calculator application.
#[derive(Debug, Clone)]
pub struct CalculatorApp {
    entry: String,
    accumulator: Option<i128>,
    pending_op: Option<CalcOp>,
    last_op: Option<CalcOp>,
    last_rhs: Option<i128>,
    expression: String,
    fresh_entry: bool,
    error: Option<CalcError>,
    hover_idx: Option<usize>,
    pressed_idx: Option<usize>,
    prev_left: bool,
}

impl Default for CalculatorApp {
    fn default() -> Self {
        Self::new()
    }
}

impl CalculatorApp {
    pub fn new() -> Self {
        Self {
            entry: String::from("0"),
            accumulator: None,
            pending_op: None,
            last_op: None,
            last_rhs: None,
            expression: String::new(),
            fresh_entry: true,
            error: None,
            hover_idx: None,
            pressed_idx: None,
            prev_left: false,
        }
    }

    /// Returns the formatted display string shown on the calculator LCD.
    pub fn display_text(&self, lang: Language) -> String {
        match self.error {
            Some(CalcError::DivZero) => tr(lang, TextKey::CalcErrorDivZero).to_string(),
            Some(CalcError::Overflow) => match lang {
                Language::Korean => String::from("오버플로"),
                Language::English => String::from("Overflow"),
            },
            None => self.entry.clone(),
        }
    }

    /// Returns the smaller upper expression history string shown on the LCD.
    pub fn expression_text(&self) -> &str {
        &self.expression
    }

    /// Returns `true` if the calculator is currently in an error state (e.g. divide by zero).
    pub const fn has_error(&self) -> bool {
        self.error.is_some()
    }

    /// Returns the exact error variant if present.
    pub const fn error(&self) -> Option<CalcError> {
        self.error
    }

    /// Resets the calculator completely (`C`).
    pub fn clear_all(&mut self) {
        self.entry.clear();
        self.entry.push('0');
        self.accumulator = None;
        self.pending_op = None;
        self.last_op = None;
        self.last_rhs = None;
        self.expression.clear();
        self.fresh_entry = true;
        self.error = None;
    }

    /// Processes a logical keypad press (`CalcKey`).
    pub fn press_key(&mut self, key: CalcKey) {
        if self.error.is_some() {
            match key {
                CalcKey::Clear | CalcKey::ClearEntry | CalcKey::Backspace => {
                    self.clear_all();
                    return;
                }
                CalcKey::Digit(_) | CalcKey::Dot => {
                    self.clear_all();
                }
                _ => return,
            }
        }

        match key {
            CalcKey::Clear => self.clear_all(),
            CalcKey::ClearEntry => {
                self.entry.clear();
                self.entry.push('0');
                self.fresh_entry = true;
            }
            CalcKey::Backspace => {
                if self.fresh_entry {
                    return;
                }
                self.entry.pop();
                if self.entry.is_empty() || self.entry == "-" || self.entry == "-0" {
                    self.entry.clear();
                    self.entry.push('0');
                    self.fresh_entry = true;
                }
            }
            CalcKey::Digit(d) => {
                let ch = (b'0' + d.min(9)) as char;
                if self.fresh_entry || self.entry == "0" {
                    self.entry.clear();
                    self.entry.push(ch);
                    self.fresh_entry = false;
                } else if self.entry.len() < MAX_INPUT_LEN {
                    self.entry.push(ch);
                }
            }
            CalcKey::Dot => {
                if self.fresh_entry {
                    self.entry.clear();
                    self.entry.push_str("0.");
                    self.fresh_entry = false;
                } else if !self.entry.contains('.') && self.entry.len() + 1 < MAX_INPUT_LEN {
                    self.entry.push('.');
                }
            }
            CalcKey::Negate => {
                if self.entry == "0" {
                    return;
                }
                if self.entry.starts_with('-') {
                    self.entry.remove(0);
                } else {
                    self.entry.insert(0, '-');
                }
                // Keep fresh_entry false if user is editing, or allow negating a result cleanly
                if self.pending_op.is_none() && self.accumulator.is_some() {
                    self.accumulator = parse_fixed(&self.entry);
                }
            }
            CalcKey::Op(op) => {
                let current = match parse_fixed(&self.entry) {
                    Some(v) => v,
                    None => {
                        self.error = Some(CalcError::Overflow);
                        return;
                    }
                };
                if let (Some(acc), Some(prev_op)) = (self.accumulator, self.pending_op) {
                    if !self.fresh_entry {
                        match apply_op(acc, current, prev_op) {
                            Ok(res) => {
                                self.accumulator = Some(res);
                                self.entry = format_fixed(res);
                                self.expression = format!("{} {}", self.entry, op.symbol());
                            }
                            Err(err) => {
                                self.error = Some(err);
                                self.expression.clear();
                                return;
                            }
                        }
                    } else {
                        self.expression = format!("{} {}", format_fixed(acc), op.symbol());
                    }
                } else {
                    self.accumulator = Some(current);
                    self.expression = format!("{} {}", format_fixed(current), op.symbol());
                }
                self.pending_op = Some(op);
                self.last_op = None;
                self.last_rhs = None;
                self.fresh_entry = true;
            }
            CalcKey::Equals => {
                let current = match parse_fixed(&self.entry) {
                    Some(v) => v,
                    None => {
                        self.error = Some(CalcError::Overflow);
                        return;
                    }
                };

                if let (Some(acc), Some(op)) = (self.accumulator, self.pending_op) {
                    self.expression =
                        format!("{} {} {} =", format_fixed(acc), op.symbol(), format_fixed(current));
                    match apply_op(acc, current, op) {
                        Ok(res) => {
                            self.entry = format_fixed(res);
                            self.accumulator = Some(res);
                            self.last_op = Some(op);
                            self.last_rhs = Some(current);
                            self.pending_op = None;
                            self.fresh_entry = true;
                        }
                        Err(err) => {
                            self.error = Some(err);
                            self.pending_op = None;
                            self.accumulator = None;
                            self.fresh_entry = true;
                        }
                    }
                } else if let (Some(op), Some(rhs)) = (self.last_op, self.last_rhs) {
                    // Repeated '=' repeats the last binary operation
                    self.expression = format!(
                        "{} {} {} =",
                        format_fixed(current),
                        op.symbol(),
                        format_fixed(rhs)
                    );
                    match apply_op(current, rhs, op) {
                        Ok(res) => {
                            self.entry = format_fixed(res);
                            self.accumulator = Some(res);
                            self.fresh_entry = true;
                        }
                        Err(err) => {
                            self.error = Some(err);
                            self.accumulator = None;
                            self.fresh_entry = true;
                        }
                    }
                }
            }
        }
    }

    fn compute_layout(rect: Rect) -> CalcLayout {
        let pad = 10i32;
        let inner = rect.inset(pad, pad);
        let lcd_h = (inner.h / 4).clamp(58, 92);
        let lcd = Rect::new(inner.x, inner.y, inner.w, lcd_h);

        let gap = 6u32;
        let grid_top = lcd.bottom() + 10;
        let grid_h = (inner.bottom() - grid_top).max(0) as u32;
        let cols = 4u32;
        let rows = 5u32;
        let cell_w = inner.w.saturating_sub(gap * (cols - 1)) / cols;
        let cell_h = grid_h.saturating_sub(gap * (rows - 1)) / rows;

        let mut buttons = [Rect::EMPTY; 20];
        for r in 0..5usize {
            for c in 0..4usize {
                let bx = inner.x + (c as u32 * (cell_w + gap)) as i32;
                let by = grid_top + (r as u32 * (cell_h + gap)) as i32;
                buttons[r * 4 + c] = Rect::new(bx, by, cell_w, cell_h);
            }
        }

        CalcLayout { lcd, buttons }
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

        // Authentic Windows 7 Aero Calculator pale ice-blue background gradient
        canvas.fill_gradient_v(rect, 0xFFEA_F2FA, 0xFFD9_E4F1);

        // Recessed glossy Aero LCD display
        let lcd = layout.lcd;
        if !lcd.is_empty() {
            canvas.fill_rounded_gradient_v(lcd, 4, 0xFFE4_EFFB, 0xFFFF_FFFF);
            // Subtle top specular inner bevel
            let top_gloss = Rect::new(lcd.x + 1, lcd.y + 1, lcd.w.saturating_sub(2), lcd.h / 3);
            canvas.fill_rect_alpha(top_gloss, 0x48FF_FFFF);
            canvas.stroke_rounded_rect(lcd, 4, 0xFF8E_9CAD);
            canvas.stroke_rounded_rect(lcd.inset(1, 1), 3, 0xB8FF_FFFF);

            // Expression history line (top-right)
            if !self.expression.is_empty() {
                let expr_size = 12u16;
                let (ew, _) = font.measure_str(expr_size, &self.expression);
                let ex = (lcd.right() - 10 - ew as i32).max(lcd.x + 8);
                let ey = lcd.y + 7;
                canvas.draw_text_clipped(
                    font,
                    expr_size,
                    lcd.inset(6, 4),
                    ex,
                    ey,
                    &self.expression,
                    0xFF56_6A80,
                );
            }

            // Main LCD value (bottom-right)
            let display = self.display_text(ctx.language);
            let main_size = if display.len() > 14 { 14u16 } else { 20u16 };
            let (tw, th) = font.measure_str(main_size, &display);
            let tx = (lcd.right() - 10 - tw as i32).max(lcd.x + 8);
            let ty = lcd.bottom() - th as i32 - 8;
            let text_col = if self.error.is_some() {
                0xFFB8_2028
            } else {
                0xFF0E_1C2C
            };
            canvas.draw_text_clipped(font, main_size, lcd.inset(6, 4), tx, ty, &display, text_col);
        }

        // 4x5 Glossy Windows 7 Aero Keypad
        for (r, row_keys) in KEYPAD.iter().enumerate() {
            for (c, &key) in row_keys.iter().enumerate() {
                let idx = r * 4 + c;
                let btn = layout.buttons[idx];
                let hovered = self.hover_idx == Some(idx);
                let pressed = self.pressed_idx == Some(idx);
                draw_calc_button(canvas, btn, key, hovered, pressed, font);
            }
        }
    }

    pub fn handle_input(
        &mut self,
        event: InputEvent,
        rect: Rect,
        _ctx: &mut AppContext<'_>,
    ) -> AppAction {
        let layout = Self::compute_layout(rect);
        match event {
            InputEvent::MouseMove { x, y, .. } => {
                self.hover_idx = layout.hit_test(x, y);
            }
            InputEvent::MouseButton { buttons, x, y } => {
                let hit = layout.hit_test(x, y);
                self.hover_idx = hit;
                let left_down = buttons.left && !self.prev_left;
                let left_up = !buttons.left && self.prev_left;
                self.prev_left = buttons.left;

                if left_down {
                    self.pressed_idx = hit;
                } else if left_up {
                    if let Some(idx) = self.pressed_idx.take() {
                        if hit == Some(idx) {
                            let key = KEYPAD[idx / 4][idx % 4];
                            self.press_key(key);
                        }
                    }
                }
            }
            InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            } => {
                if let Some(calc_key) = map_key_event(code, ch, modifiers.shift) {
                    self.press_key(calc_key);
                }
            }
            _ => {}
        }
        AppAction::None
    }
}

struct CalcLayout {
    lcd: Rect,
    buttons: [Rect; 20],
}

impl CalcLayout {
    fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        for (i, r) in self.buttons.iter().enumerate() {
            if r.contains(x, y) {
                return Some(i);
            }
        }
        None
    }
}

fn draw_calc_button(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    key: CalcKey,
    hovered: bool,
    pressed: bool,
    font: &FontRenderer<'_>,
) {
    if rect.w < 4 || rect.h < 4 {
        return;
    }
    let radius = 3u32;

    if hovered && !pressed {
        canvas.fill_rounded_rect(rect.outset(1, 1), radius + 1, 0x4838_B4FF);
    }

    let (top0, top1, bot0, bot1, border, fg) = if pressed {
        (
            0xFFD8_ECFA,
            0xFFB8_DDF4,
            0xFF8C_C6EA,
            0xFF68_B0DC,
            0xFF2B_6898,
            0xFF0A_1A28,
        )
    } else if hovered {
        // Warm golden/amber Vista-7 Calc hover glow or sky glow for '='
        if key == CalcKey::Equals {
            (
                0xFFD4_F0FF,
                0xFFA4_DCFC,
                0xFF62_BCF4,
                0xFF3E_9CE2,
                0xFF1F_6AA8,
                0xFF06_1828,
            )
        } else {
            (
                0xFFFF_F6E4,
                0xFFFF_E4B0,
                0xFFFF_CE74,
                0xFFFF_DF9A,
                0xFFC8_8A28,
                0xFF1E_1810,
            )
        }
    } else if key == CalcKey::Equals {
        (
            0xFFD8_EEFC,
            0xFFAE_D9F6,
            0xFF74_B8E8,
            0xFF56_A2DC,
            0xFF2C_6E9E,
            0xFF0A_1E34,
        )
    } else if key.is_digit_or_dot() {
        // Bright ivory-white Vista/7 digit button
        (
            0xFFFC_FEFF,
            0xFFF2_F6FA,
            0xFFE6_EEF6,
            0xFFF2_F7FC,
            0xFF87_97AA,
            0xFF16_283C,
        )
    } else {
        // Cool slate-blue Aero function/operator button
        (
            0xFFF0_F5FA,
            0xFFE0_E9F3,
            0xFFD0_DCE9,
            0xFFDF_E8F2,
            0xFF7D_8E9F,
            0xFF18_2C42,
        )
    };

    let split_h = (rect.h * 48 / 100).max(1);
    let top_rect = Rect::new(rect.x, rect.y, rect.w, split_h);
    let bot_rect = Rect::new(rect.x, rect.y + split_h as i32, rect.w, rect.h - split_h);

    canvas.fill_rounded_gradient_v_corners(top_rect, radius, radius, 0, 0, top0, top1);
    if !bot_rect.is_empty() {
        canvas.fill_rounded_gradient_v_corners(bot_rect, 0, 0, radius, radius, bot0, bot1);
    }

    let inner = rect.inset(1, 1);
    if !inner.is_empty() {
        canvas.stroke_rounded_rect(inner, radius.saturating_sub(1), 0xB8FF_FFFF);
    }
    canvas.stroke_rounded_rect(rect, radius, border);

    let label = key.label();
    let size_px = 14u16;
    let (tw, th) = font.measure_str(size_px, label);
    let off = if pressed { 1 } else { 0 };
    let tx = rect.x + ((rect.w as i32 - tw as i32) / 2) + off;
    let ty = rect.y + ((rect.h as i32 - th as i32) / 2) + off;
    canvas.draw_text_clipped(font, size_px, rect.inset(2, 1), tx, ty, label, fg);
}

fn map_key_event(code: KeyCode, ch: Option<char>, shift: bool) -> Option<CalcKey> {
    if let Some(c) = ch {
        match c {
            '0'..='9' => return Some(CalcKey::Digit((c as u8) - b'0')),
            '.' => return Some(CalcKey::Dot),
            '+' => return Some(CalcKey::Op(CalcOp::Add)),
            '-' => return Some(CalcKey::Op(CalcOp::Sub)),
            '*' | 'x' | 'X' => return Some(CalcKey::Op(CalcOp::Mul)),
            '/' => return Some(CalcKey::Op(CalcOp::Div)),
            '=' => return Some(CalcKey::Equals),
            'c' | 'C' => return Some(CalcKey::Clear),
            _ => {}
        }
    }

    match code {
        KeyCode::Digit0 if !shift => Some(CalcKey::Digit(0)),
        KeyCode::Digit1 if !shift => Some(CalcKey::Digit(1)),
        KeyCode::Digit2 if !shift => Some(CalcKey::Digit(2)),
        KeyCode::Digit3 if !shift => Some(CalcKey::Digit(3)),
        KeyCode::Digit4 if !shift => Some(CalcKey::Digit(4)),
        KeyCode::Digit5 if !shift => Some(CalcKey::Digit(5)),
        KeyCode::Digit6 if !shift => Some(CalcKey::Digit(6)),
        KeyCode::Digit7 if !shift => Some(CalcKey::Digit(7)),
        KeyCode::Digit8 if shift => Some(CalcKey::Op(CalcOp::Mul)),
        KeyCode::Digit8 => Some(CalcKey::Digit(8)),
        KeyCode::Digit9 if !shift => Some(CalcKey::Digit(9)),
        KeyCode::Period => Some(CalcKey::Dot),
        KeyCode::Minus => Some(CalcKey::Op(CalcOp::Sub)),
        KeyCode::Slash => Some(CalcKey::Op(CalcOp::Div)),
        KeyCode::Equal if shift => Some(CalcKey::Op(CalcOp::Add)),
        KeyCode::Equal | KeyCode::Enter => Some(CalcKey::Equals),
        KeyCode::Backspace => Some(CalcKey::Backspace),
        KeyCode::Escape => Some(CalcKey::Clear),
        KeyCode::Delete => Some(CalcKey::ClearEntry),
        _ => None,
    }
}

/// Parses a decimal string (e.g. `"-125.5"`) into a fixed-point `i128` scaled by `SCALE`.
fn parse_fixed(s: &str) -> Option<i128> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };

    let (int_str, frac_str) = match rest.split_once('.') {
        Some((i, f)) => (i, f),
        None => (rest, ""),
    };

    let int_part: i128 = if int_str.is_empty() {
        0
    } else {
        int_str.parse::<i128>().ok()?
    };

    let mut frac_part: i128 = 0;
    let mut digits_used = 0usize;
    for b in frac_str.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        if digits_used < FRAC_DIGITS {
            frac_part = frac_part * 10 + (b - b'0') as i128;
            digits_used += 1;
        }
    }
    while digits_used < FRAC_DIGITS {
        frac_part *= 10;
        digits_used += 1;
    }

    let scaled = int_part.checked_mul(SCALE)?.checked_add(frac_part)?;
    if neg {
        scaled.checked_neg()
    } else {
        Some(scaled)
    }
}

/// Formats a fixed-point `i128` scaled by `SCALE` into a clean minimal decimal string.
fn format_fixed(val: i128) -> String {
    if val == 0 {
        return String::from("0");
    }
    let neg = val < 0;
    let abs_u: u128 = val.unsigned_abs();
    let scale_u: u128 = SCALE as u128;
    let int_part = abs_u / scale_u;
    let frac_part = abs_u % scale_u;

    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&format!("{}", int_part));

    if frac_part != 0 {
        let mut frac_str = format!("{:09}", frac_part);
        while frac_str.ends_with('0') {
            frac_str.pop();
        }
        out.push('.');
        out.push_str(&frac_str);
    }
    out
}

fn apply_op(a: i128, b: i128, op: CalcOp) -> Result<i128, CalcError> {
    match op {
        CalcOp::Add => a.checked_add(b).ok_or(CalcError::Overflow),
        CalcOp::Sub => a.checked_sub(b).ok_or(CalcError::Overflow),
        CalcOp::Mul => {
            if let Some(prod) = a.checked_mul(b) {
                let half = if prod >= 0 { SCALE / 2 } else { -(SCALE / 2) };
                Ok((prod + half) / SCALE)
            } else {
                // Split fallback: a = qa * SCALE + ra
                let qa = a / SCALE;
                let ra = a % SCALE;
                let term1 = qa.checked_mul(b).ok_or(CalcError::Overflow)?;
                let term2 = ra.checked_mul(b).ok_or(CalcError::Overflow)? / SCALE;
                term1.checked_add(term2).ok_or(CalcError::Overflow)
            }
        }
        CalcOp::Div => {
            if b == 0 {
                return Err(CalcError::DivZero);
            }
            if let Some(num) = a.checked_mul(SCALE) {
                let sign = if (num >= 0) == (b >= 0) { 1i128 } else { -1i128 };
                let abs_b = b.unsigned_abs();
                let abs_num = num.unsigned_abs();
                let rounded = (abs_num + abs_b / 2) / abs_b;
                let res = i128::try_from(rounded).map_err(|_| CalcError::Overflow)?;
                res.checked_mul(sign).ok_or(CalcError::Overflow)
            } else {
                // Split fallback: (a / b) * SCALE + ((a % b) * SCALE) / b
                let q = a / b;
                let r = a % b;
                let term1 = q.checked_mul(SCALE).ok_or(CalcError::Overflow)?;
                let term2 = r.checked_mul(SCALE).ok_or(CalcError::Overflow)? / b;
                term1.checked_add(term2).ok_or(CalcError::Overflow)
            }
        }
    }
}
