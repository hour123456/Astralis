//! Complete Korean 2-Beolsik (2벌식, KS X 5002) Hangul Input Method Editor (`HangulIme`).
//!
//! Supports all 19 choseong (including shifted double consonants `ㅃㅉㄸㄲㅆ`),
//! all 21 jungseong (including shifted `ㅒㅖ` and compound vowels `ㅘㅙㅚㅝㅞㅟㅢ`),
//! all 27 jongseong (including all 11 compound codas `ㄳㄵㄶㄺㄻㄼㄽㄾㄿㅀㅄ`),
//! automatic jongseong splitting when followed by a vowel, and step-by-step Backspace decomposition.

use alloc::string::String;
use astralis_abi::{KeyCode, Modifiers};

/// Active input mode of [`HangulIme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImeMode {
    #[default]
    Hangul,
    English,
}

/// Output produced by feeding a character or key event into [`HangulIme`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImeOutput {
    /// Finalized text committed to the target text field (0, 1, or 2 characters).
    pub committed: String,
    /// `true` when Backspace was pressed with no active Hangul preedit syllable,
    /// instructing the caller to delete one character from its text buffer.
    pub delete_backward: bool,
}

/// Internal Jamo key classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JamoKey {
    Consonant(u8), // Choseong index 0..19
    Vowel(u8),     // Jungseong index 0..21
}

/// Active Hangul syllable composition state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ComposeState {
    #[default]
    Empty,
    Cho(u8),
    Jung(u8),
    ChoJung(u8, u8),
    ChoJungJong(u8, u8, u8),
}

/// Compatibility Jamo codepoints for standalone Choseong (`0..19`).
const COMPAT_CHO: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

/// Maps a US QWERTY ASCII key character to a Korean 2-Beolsik Jamo.
#[inline]
const fn map_2beolsik(ch: char) -> Option<JamoKey> {
    match ch {
        // Shifted double consonants
        'Q' => Some(JamoKey::Consonant(8)),  // ㅃ
        'W' => Some(JamoKey::Consonant(13)), // ㅉ
        'E' => Some(JamoKey::Consonant(4)),  // ㄸ
        'R' => Some(JamoKey::Consonant(1)),  // ㄲ
        'T' => Some(JamoKey::Consonant(10)), // ㅆ
        // Shifted vowels
        'O' => Some(JamoKey::Vowel(3)), // ㅒ
        'P' => Some(JamoKey::Vowel(7)), // ㅖ
        // Standard consonants (case-insensitive for remaining shifted keys)
        'r' => Some(JamoKey::Consonant(0)),       // ㄱ
        's' | 'S' => Some(JamoKey::Consonant(2)), // ㄴ
        'e' => Some(JamoKey::Consonant(3)),       // ㄷ
        'f' | 'F' => Some(JamoKey::Consonant(5)), // ㄹ
        'a' | 'A' => Some(JamoKey::Consonant(6)), // ㅁ
        'q' => Some(JamoKey::Consonant(7)),       // ㅂ
        't' => Some(JamoKey::Consonant(9)),       // ㅅ
        'd' | 'D' => Some(JamoKey::Consonant(11)), // ㅇ
        'w' => Some(JamoKey::Consonant(12)),      // ㅈ
        'c' | 'C' => Some(JamoKey::Consonant(14)), // ㅊ
        'z' | 'Z' => Some(JamoKey::Consonant(15)), // ㅋ
        'x' | 'X' => Some(JamoKey::Consonant(16)), // ㅌ
        'v' | 'V' => Some(JamoKey::Consonant(17)), // ㅍ
        'g' | 'G' => Some(JamoKey::Consonant(18)), // ㅎ
        // Standard vowels
        'k' | 'K' => Some(JamoKey::Vowel(0)),  // ㅏ
        'o' => Some(JamoKey::Vowel(1)),        // ㅐ
        'i' | 'I' => Some(JamoKey::Vowel(2)),  // ㅑ
        'j' | 'J' => Some(JamoKey::Vowel(4)),  // ㅓ
        'p' => Some(JamoKey::Vowel(5)),        // ㅔ
        'u' | 'U' => Some(JamoKey::Vowel(6)),  // ㅕ
        'h' | 'H' => Some(JamoKey::Vowel(8)),  // ㅗ
        'y' | 'Y' => Some(JamoKey::Vowel(12)), // ㅛ
        'n' | 'N' => Some(JamoKey::Vowel(13)), // ㅜ
        'b' | 'B' => Some(JamoKey::Vowel(17)), // ㅠ
        'm' | 'M' => Some(JamoKey::Vowel(18)), // ㅡ
        'l' | 'L' => Some(JamoKey::Vowel(20)), // ㅣ
        _ => None,
    }
}

/// Converts a Choseong index (`0..19`) into its Jongseong index (`1..=27`), if valid as a coda.
/// Note that `ㄸ`(4), `ㅃ`(8), and `ㅉ`(13) cannot appear as Hangul final consonants.
#[inline]
const fn cho_to_jong(cho: u8) -> Option<u8> {
    match cho {
        0 => Some(1),   // ㄱ
        1 => Some(2),   // ㄲ
        2 => Some(4),   // ㄴ
        3 => Some(7),   // ㄷ
        4 => None,      // ㄸ
        5 => Some(8),   // ㄹ
        6 => Some(16),  // ㅁ
        7 => Some(17),  // ㅂ
        8 => None,      // ㅃ
        9 => Some(19),  // ㅅ
        10 => Some(20), // ㅆ
        11 => Some(21), // ㅇ
        12 => Some(22), // ㅈ
        13 => None,     // ㅉ
        14 => Some(23), // ㅊ
        15 => Some(24), // ㅋ
        16 => Some(25), // ㅌ
        17 => Some(26), // ㅍ
        18 => Some(27), // ㅎ
        _ => None,
    }
}

/// Converts a single (non-compound) Jongseong index into its corresponding Choseong index.
#[inline]
const fn single_jong_to_cho(jong: u8) -> Option<u8> {
    match jong {
        1 => Some(0),   // ㄱ
        2 => Some(1),   // ㄲ
        4 => Some(2),   // ㄴ
        7 => Some(3),   // ㄷ
        8 => Some(5),   // ㄹ
        16 => Some(6),  // ㅁ
        17 => Some(7),  // ㅂ
        19 => Some(9),  // ㅅ
        20 => Some(10), // ㅆ
        21 => Some(11), // ㅇ
        22 => Some(12), // ㅈ
        23 => Some(14), // ㅊ
        24 => Some(15), // ㅋ
        25 => Some(16), // ㅌ
        26 => Some(17), // ㅍ
        27 => Some(18), // ㅎ
        _ => None,
    }
}

/// Combines two vowels into a compound Jungseong (`ㅘㅙㅚㅝㅞㅟㅢ`).
#[inline]
const fn combine_jung(first: u8, second: u8) -> Option<u8> {
    match (first, second) {
        (8, 0) => Some(9),   // ㅗ + ㅏ = ㅘ
        (8, 1) => Some(10),  // ㅗ + ㅐ = ㅙ
        (8, 20) => Some(11), // ㅗ + ㅣ = ㅚ
        (13, 4) => Some(14), // ㅜ + ㅓ = ㅝ
        (13, 5) => Some(15), // ㅜ + ㅔ = ㅞ
        (13, 20) => Some(16), // ㅜ + ㅣ = ㅟ
        (18, 20) => Some(19), // ㅡ + ㅣ = ㅢ
        _ => None,
    }
}

/// Decomposes a compound Jungseong back into its base vowel (for Backspace).
#[inline]
const fn split_jung(jung: u8) -> Option<u8> {
    match jung {
        9..=11 => Some(8),   // ㅘㅙㅚ -> ㅗ
        14..=16 => Some(13), // ㅝㅞㅟ -> ㅜ
        19 => Some(18),           // ㅢ -> ㅡ
        _ => None,
    }
}

/// Combines a single Jongseong and an incoming Choseong into a compound Jongseong (`ㄳ..ㅄ`).
#[inline]
const fn combine_jong(jong: u8, next_cho: u8) -> Option<u8> {
    match (jong, next_cho) {
        (1, 9) => Some(3),   // ㄱ + ㅅ = ㄳ
        (4, 12) => Some(5),  // ㄴ + ㅈ = ㄵ
        (4, 18) => Some(6),  // ㄴ + ㅎ = ㄶ
        (8, 0) => Some(9),   // ㄹ + ㄱ = ㄺ
        (8, 6) => Some(10),  // ㄹ + ㅁ = ㄻ
        (8, 7) => Some(11),  // ㄹ + ㅂ = ㄼ
        (8, 9) => Some(12),  // ㄹ + ㅅ = ㄽ
        (8, 16) => Some(13), // ㄹ + ㅌ = ㄾ
        (8, 17) => Some(14), // ㄹ + ㅍ = ㄿ
        (8, 18) => Some(15), // ㄹ + ㅎ = ㅀ
        (17, 9) => Some(18), // ㅂ + ㅅ = ㅄ
        _ => None,
    }
}

/// Splits a compound Jongseong into `(remaining_jong, detached_cho)`.
#[inline]
const fn split_compound_jong(jong: u8) -> Option<(u8, u8)> {
    match jong {
        3 => Some((1, 9)),   // ㄳ -> ㄱ + ㅅ
        5 => Some((4, 12)),  // ㄵ -> ㄴ + ㅈ
        6 => Some((4, 18)),  // ㄶ -> ㄴ + ㅎ
        9 => Some((8, 0)),   // ㄺ -> ㄹ + ㄱ
        10 => Some((8, 6)),  // ㄻ -> ㄹ + ㅁ
        11 => Some((8, 7)),  // ㄼ -> ㄹ + ㅂ
        12 => Some((8, 9)),  // ㄽ -> ㄹ + ㅅ
        13 => Some((8, 16)), // ㄾ -> ㄹ + ㅌ
        14 => Some((8, 17)), // ㄿ -> ㄹ + ㅍ
        15 => Some((8, 18)), // ㅀ -> ㄹ + ㅎ
        18 => Some((17, 9)), // ㅄ -> ㅂ + ㅅ
        _ => None,
    }
}

/// Composes a Unicode Hangul syllable (`U+AC00..=U+D7A3`).
#[inline]
const fn compose_syllable(cho: u8, jung: u8, jong: u8) -> char {
    let cp = 0xAC00 + ((cho as u32) * 21 + (jung as u32)) * 28 + (jong as u32);
    match char::from_u32(cp) {
        Some(c) => c,
        None => '\u{FFFD}',
    }
}

#[inline]
const fn compat_jung(jung: u8) -> char {
    match char::from_u32(0x314F + jung as u32) {
        Some(c) => c,
        None => '\u{FFFD}',
    }
}

/// Stateful Korean 2-Beolsik / English Input Method Editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HangulIme {
    mode: ImeMode,
    state: ComposeState,
}

impl Default for HangulIme {
    fn default() -> Self {
        Self::new()
    }
}

impl HangulIme {
    /// Creates a new [`HangulIme`] starting in Korean (`ImeMode::Hangul`) mode.
    #[inline]
    pub const fn new() -> Self {
        Self {
            mode: ImeMode::Hangul,
            state: ComposeState::Empty,
        }
    }

    /// Creates a new [`HangulIme`] with an explicit initial [`ImeMode`].
    #[inline]
    pub const fn with_mode(mode: ImeMode) -> Self {
        Self {
            mode,
            state: ComposeState::Empty,
        }
    }

    /// Returns the active [`ImeMode`] (`Hangul` or `English`).
    #[inline]
    pub const fn mode(&self) -> ImeMode {
        self.mode
    }

    /// Switches to `mode`, flushing and returning any active composing character if switching away.
    pub fn set_mode(&mut self, mode: ImeMode) -> Option<char> {
        if self.mode == mode {
            return None;
        }
        let flushed = self.flush();
        self.mode = mode;
        flushed
    }

    /// Toggles between `ImeMode::Hangul` and `ImeMode::English`, flushing any active preedit syllable.
    pub fn toggle_mode(&mut self) -> Option<char> {
        let next = match self.mode {
            ImeMode::Hangul => ImeMode::English,
            ImeMode::English => ImeMode::Hangul,
        };
        self.set_mode(next)
    }

    /// Returns the currently composing (preedit) Hangul character, if any.
    pub const fn composing_char(&self) -> Option<char> {
        match self.state {
            ComposeState::Empty => None,
            ComposeState::Cho(cho) => Some(COMPAT_CHO[cho as usize]),
            ComposeState::Jung(jung) => Some(compat_jung(jung)),
            ComposeState::ChoJung(cho, jung) => Some(compose_syllable(cho, jung, 0)),
            ComposeState::ChoJungJong(cho, jung, jong) => Some(compose_syllable(cho, jung, jong)),
        }
    }

    /// Returns `true` if a Hangul syllable or Jamo is currently in preedit composition.
    #[inline]
    pub const fn is_composing(&self) -> bool {
        !matches!(self.state, ComposeState::Empty)
    }

    /// Finalizes and clears the active preedit syllable, returning it if present.
    pub fn flush(&mut self) -> Option<char> {
        let ch = self.composing_char();
        self.state = ComposeState::Empty;
        ch
    }

    /// Discards any in-progress preedit syllable without committing it.
    #[inline]
    pub fn reset(&mut self) {
        self.state = ComposeState::Empty;
    }

    /// Processes a Backspace keypress: decomposes the active Hangul syllable step-by-step,
    /// or signals `delete_backward = true` when no syllable is composing.
    pub fn process_backspace(&mut self) -> ImeOutput {
        match self.state {
            ComposeState::Empty => ImeOutput {
                committed: String::new(),
                delete_backward: true,
            },
            ComposeState::Cho(_) => {
                self.state = ComposeState::Empty;
                ImeOutput::default()
            }
            ComposeState::Jung(jung) => {
                if let Some(base) = split_jung(jung) {
                    self.state = ComposeState::Jung(base);
                } else {
                    self.state = ComposeState::Empty;
                }
                ImeOutput::default()
            }
            ComposeState::ChoJung(cho, jung) => {
                if let Some(base) = split_jung(jung) {
                    self.state = ComposeState::ChoJung(cho, base);
                } else {
                    self.state = ComposeState::Cho(cho);
                }
                ImeOutput::default()
            }
            ComposeState::ChoJungJong(cho, jung, jong) => {
                if let Some((rem_jong, _)) = split_compound_jong(jong) {
                    self.state = ComposeState::ChoJungJong(cho, jung, rem_jong);
                } else {
                    self.state = ComposeState::ChoJung(cho, jung);
                }
                ImeOutput::default()
            }
        }
    }

    /// Processes a typed character `ch` in the active [`ImeMode`].
    pub fn process_char(&mut self, ch: char) -> ImeOutput {
        let mut out = ImeOutput::default();
        if self.mode == ImeMode::English {
            if let Some(f) = self.flush() {
                out.committed.push(f);
            }
            out.committed.push(ch);
            return out;
        }

        let Some(jamo) = map_2beolsik(ch) else {
            // Non-Jamo character (space, digit, punctuation): flush preedit then emit char directly.
            if let Some(f) = self.flush() {
                out.committed.push(f);
            }
            out.committed.push(ch);
            return out;
        };

        match jamo {
            JamoKey::Consonant(c) => self.push_consonant(c, &mut out.committed),
            JamoKey::Vowel(v) => self.push_vowel(v, &mut out.committed),
        }
        out
    }

    /// Processes a high-level [`KeyCode`] + optional translated character and [`Modifiers`].
    pub fn process_key(
        &mut self,
        code: KeyCode,
        ch: Option<char>,
        modifiers: Modifiers,
    ) -> ImeOutput {
        let mut out = ImeOutput::default();

        if code == KeyCode::HangulToggle {
            if let Some(f) = self.toggle_mode() {
                out.committed.push(f);
            }
            return out;
        }

        if code == KeyCode::Backspace {
            return self.process_backspace();
        }

        // Flush on control shortcuts or navigation/commit keys without swallowing the shortcut.
        if modifiers.ctrl || modifiers.alt || modifiers.super_key {
            if let Some(f) = self.flush() {
                out.committed.push(f);
            }
            return out;
        }

        match code {
            KeyCode::Enter | KeyCode::Tab | KeyCode::Escape | KeyCode::ArrowLeft
            | KeyCode::ArrowRight | KeyCode::ArrowUp | KeyCode::ArrowDown | KeyCode::Home
            | KeyCode::End | KeyCode::Delete => {
                if let Some(f) = self.flush() {
                    out.committed.push(f);
                }
                return out;
            }
            _ => {}
        }

        if let Some(c) = ch {
            if !c.is_control() {
                return self.process_char(c);
            }
        }
        out
    }

    /// Convenience helper: feeds every character of `keys` in order and flushes the final syllable.
    pub fn feed_str(&mut self, keys: &str) -> String {
        let mut result = String::new();
        for ch in keys.chars() {
            let step = self.process_char(ch);
            result.push_str(&step.committed);
        }
        if let Some(last) = self.flush() {
            result.push(last);
        }
        result
    }

    fn push_consonant(&mut self, c: u8, committed: &mut String) {
        match self.state {
            ComposeState::Empty => {
                self.state = ComposeState::Cho(c);
            }
            ComposeState::Cho(prev_c) => {
                committed.push(COMPAT_CHO[prev_c as usize]);
                self.state = ComposeState::Cho(c);
            }
            ComposeState::Jung(prev_v) => {
                committed.push(compat_jung(prev_v));
                self.state = ComposeState::Cho(c);
            }
            ComposeState::ChoJung(cho, jung) => {
                if let Some(jong) = cho_to_jong(c) {
                    self.state = ComposeState::ChoJungJong(cho, jung, jong);
                } else {
                    // Double consonants ㄸ/ㅃ/ㅉ cannot be jongseong; commit and start next syllable.
                    committed.push(compose_syllable(cho, jung, 0));
                    self.state = ComposeState::Cho(c);
                }
            }
            ComposeState::ChoJungJong(cho, jung, jong) => {
                if let Some(compound) = combine_jong(jong, c) {
                    self.state = ComposeState::ChoJungJong(cho, jung, compound);
                } else {
                    committed.push(compose_syllable(cho, jung, jong));
                    self.state = ComposeState::Cho(c);
                }
            }
        }
    }

    fn push_vowel(&mut self, v: u8, committed: &mut String) {
        match self.state {
            ComposeState::Empty => {
                self.state = ComposeState::Jung(v);
            }
            ComposeState::Cho(cho) => {
                self.state = ComposeState::ChoJung(cho, v);
            }
            ComposeState::Jung(prev_v) => {
                if let Some(compound) = combine_jung(prev_v, v) {
                    self.state = ComposeState::Jung(compound);
                } else {
                    committed.push(compat_jung(prev_v));
                    self.state = ComposeState::Jung(v);
                }
            }
            ComposeState::ChoJung(cho, jung) => {
                if let Some(compound) = combine_jung(jung, v) {
                    self.state = ComposeState::ChoJung(cho, compound);
                } else {
                    committed.push(compose_syllable(cho, jung, 0));
                    self.state = ComposeState::Jung(v);
                }
            }
            ComposeState::ChoJungJong(cho, jung, jong) => {
                // Automatic jongseong split when a vowel immediately follows!
                if let Some((rem_jong, next_cho)) = split_compound_jong(jong) {
                    committed.push(compose_syllable(cho, jung, rem_jong));
                    self.state = ComposeState::ChoJung(next_cho, v);
                } else if let Some(next_cho) = single_jong_to_cho(jong) {
                    committed.push(compose_syllable(cho, jung, 0));
                    self.state = ComposeState::ChoJung(next_cho, v);
                } else {
                    committed.push(compose_syllable(cho, jung, jong));
                    self.state = ComposeState::Jung(v);
                }
            }
        }
    }
}
