//! Legacy PC Speaker fallback driver using 8254 PIT Channel 2 (`0x43`/`0x42`)
//! and System Control Port B (`0x61`).
//!
//! Provides both blocking [`AudioDevice::play_tone`] / [`AudioDevice::play_pcm_i16`]
//! playback and a non-blocking tick-driven note sequencer for system alert beeps when
//! no Intel HD Audio codec is attached.

use alloc::string::String;
use astralis_abi::{AudioDevice, AudioDeviceInfo, HalError};

use crate::io;

/// Legacy 8254 Programmable Interval Timer oscillator base clock (1.193182 MHz).
pub const PIT_BASE_FREQ_HZ: u32 = 1_193_182;

/// PIT Channel 2 Data I/O port.
pub const PIT_CH2_DATA_PORT: u16 = 0x0042;

/// PIT Mode/Command Register I/O port.
pub const PIT_CMD_PORT: u16 = 0x0043;

/// System Control Port B (PC Speaker gate & output enable).
pub const SPEAKER_CTRL_PORT: u16 = 0x0061;

/// PIT command: Channel 2 (`0b10 << 6`), lobyte/hibyte (`0b11 << 4`),
/// Mode 3 Square Wave Generator (`0b011 << 1`), binary counter (`0`).
pub const PIT_CMD_CH2_SQUARE_WAVE: u8 = 0xB6;

/// Port `0x61` bits 0 (PIT Ch2 Gate) and 1 (Speaker Data Enable).
pub const SPEAKER_GATE_MASK: u8 = 0x03;

/// Minimum audible PC speaker frequency supported by a 16-bit PIT divisor (`1_193_182 / 65535 ≈ 18.2 Hz`).
pub const MIN_FREQ_HZ: u32 = 20;

/// Maximum practical PC speaker frequency (`20 kHz`).
pub const MAX_FREQ_HZ: u32 = 20_000;

/// Computes the 16-bit PIT Channel 2 reload divisor for `freq_hz`.
///
/// Returns `None` if `freq_hz` is outside `[MIN_FREQ_HZ, MAX_FREQ_HZ]` or yields an invalid divisor.
#[inline]
pub const fn pit_divisor_for_freq(freq_hz: u32) -> Option<u16> {
    if freq_hz < MIN_FREQ_HZ || freq_hz > MAX_FREQ_HZ {
        return None;
    }
    let div = (PIT_BASE_FREQ_HZ + (freq_hz / 2)) / freq_hz;
    if div < 2 || div > u16::MAX as u32 {
        return None;
    }
    Some(div as u16)
}

/// Port I/O & delay abstraction for [`PcSpeaker`], enabling deterministic host unit tests.
pub trait PcSpeakerIo: Send {
    fn read_port(&self, port: u16) -> u8;
    fn write_port(&mut self, port: u16, value: u8);
    fn delay_ms(&mut self, ms: u32);
}

/// Real x86-64 hardware I/O backend for [`PcSpeaker`].
#[derive(Debug, Default, Clone, Copy)]
pub struct HardwarePcSpeakerIo;

impl PcSpeakerIo for HardwarePcSpeakerIo {
    #[inline]
    fn read_port(&self, port: u16) -> u8 {
        // Safety: only invoked with PIT / System Control Port B (`0x42`, `0x43`, `0x61`).
        unsafe { io::inb(port) }
    }

    #[inline]
    fn write_port(&mut self, port: u16, value: u8) {
        // Safety: only invoked with PIT / System Control Port B (`0x42`, `0x43`, `0x61`).
        unsafe {
            io::outb(port, value);
        }
    }

    #[inline]
    fn delay_ms(&mut self, ms: u32) {
        io::delay_us((ms as u64).saturating_mul(1_000));
    }
}

/// Active non-blocking note sequence state for [`PcSpeaker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoteSequenceState {
    notes: &'static [(u32, u32)],
    index: usize,
    note_end_ms: u64,
}

/// Legacy PIT Channel 2 + Port `0x61` PC Speaker driver implementing [`AudioDevice`].
pub struct PcSpeaker<I: PcSpeakerIo = HardwarePcSpeakerIo> {
    io: I,
    volume_percent: u8,
    muted: bool,
    active_freq_hz: Option<u32>,
    sequence: Option<NoteSequenceState>,
}

impl PcSpeaker<HardwarePcSpeakerIo> {
    /// Creates a new hardware PC Speaker driver instance (initially silent, 80% logical volume).
    pub const fn new() -> Self {
        Self::with_io(HardwarePcSpeakerIo)
    }
}

impl Default for PcSpeaker<HardwarePcSpeakerIo> {
    fn default() -> Self {
        Self::new()
    }
}

impl<I: PcSpeakerIo> PcSpeaker<I> {
    /// Creates a PC Speaker driver backed by a custom [`PcSpeakerIo`] implementation.
    pub const fn with_io(io: I) -> Self {
        Self {
            io,
            volume_percent: 80,
            muted: false,
            active_freq_hz: None,
            sequence: None,
        }
    }

    /// Returns a reference to the underlying I/O backend (useful for unit tests).
    pub const fn io(&self) -> &I {
        &self.io
    }

    /// Returns a mutable reference to the underlying I/O backend.
    pub fn io_mut(&mut self) -> &mut I {
        &mut self.io
    }

    /// Returns the currently sounding tone frequency in Hz, or `None` when silent.
    pub const fn active_frequency_hz(&self) -> Option<u32> {
        self.active_freq_hz
    }

    /// Returns `true` if a tone or non-blocking note sequence is currently active.
    pub const fn is_playing(&self) -> bool {
        self.active_freq_hz.is_some() || self.sequence.is_some()
    }

    /// Programs PIT Channel 2 to `freq_hz` and enables the PC Speaker gate on port `0x61`.
    pub fn beep_on(&mut self, freq_hz: u32) -> Result<(), HalError> {
        let divisor = pit_divisor_for_freq(freq_hz).ok_or(HalError::InvalidParam)?;
        if self.muted || self.volume_percent == 0 {
            self.silence();
            return Ok(());
        }

        self.io.write_port(PIT_CMD_PORT, PIT_CMD_CH2_SQUARE_WAVE);
        self.io.write_port(PIT_CH2_DATA_PORT, (divisor & 0xFF) as u8);
        self.io.write_port(PIT_CH2_DATA_PORT, (divisor >> 8) as u8);

        let cur = self.io.read_port(SPEAKER_CTRL_PORT);
        if (cur & SPEAKER_GATE_MASK) != SPEAKER_GATE_MASK {
            self.io
                .write_port(SPEAKER_CTRL_PORT, cur | SPEAKER_GATE_MASK);
        }
        self.active_freq_hz = Some(freq_hz);
        Ok(())
    }

    /// Immediately silences the PC Speaker while preserving unrelated bits `[7:2]` of port `0x61`.
    pub fn silence(&mut self) {
        let cur = self.io.read_port(SPEAKER_CTRL_PORT);
        self.io
            .write_port(SPEAKER_CTRL_PORT, cur & !SPEAKER_GATE_MASK);
        self.active_freq_hz = None;
    }

    /// Stops any active note sequence and silences the speaker.
    pub fn stop(&mut self) {
        self.sequence = None;
        self.silence();
    }

    /// Starts a non-blocking sequence of `(freq_hz, duration_ms)` notes (`freq_hz == 0` = rest).
    pub fn start_sequence(&mut self, notes: &'static [(u32, u32)], now_ms: u64) {
        self.sequence = None;
        if notes.is_empty() || self.muted || self.volume_percent == 0 {
            self.silence();
            return;
        }
        let (freq, dur) = notes[0];
        if freq > 0 {
            let _ = self.beep_on(freq);
        } else {
            self.silence();
        }
        self.sequence = Some(NoteSequenceState {
            notes,
            index: 0,
            note_end_ms: now_ms.saturating_add(dur as u64),
        });
    }

    /// Advances the non-blocking note sequence based on monotonic `now_ms`.
    ///
    /// Returns `true` while the sequence is still playing, `false` once finished and silenced.
    pub fn poll_sequence(&mut self, now_ms: u64) -> bool {
        let Some(mut state) = self.sequence else {
            return false;
        };

        if self.muted || self.volume_percent == 0 {
            self.stop();
            return false;
        }

        if now_ms < state.note_end_ms {
            return true;
        }

        state.index += 1;
        if state.index >= state.notes.len() {
            self.stop();
            return false;
        }

        let (freq, dur) = state.notes[state.index];
        if freq > 0 {
            let _ = self.beep_on(freq);
        } else {
            self.silence();
        }
        state.note_end_ms = now_ms.saturating_add(dur as u64);
        self.sequence = Some(state);
        true
    }
}

impl<I: PcSpeakerIo> Drop for PcSpeaker<I> {
    fn drop(&mut self) {
        if self.active_freq_hz.is_some() {
            self.silence();
        }
    }
}

/// Estimates dominant frequency in Hz from a PCM slice via zero-crossing rate on channel 0.
pub fn estimate_dominant_freq_hz(samples: &[i16], sample_rate_hz: u32, channels: u8) -> Option<u32> {
    let ch = channels as usize;
    if ch == 0 || sample_rate_hz == 0 || samples.len() < ch * 8 {
        return None;
    }
    let frames = samples.len() / ch;
    let mut crossings: u64 = 0;
    let mut max_abs: u16 = 0;
    let mut prev = samples[0];
    for f in 1..frames {
        let cur = samples[f * ch];
        let a = cur.unsigned_abs();
        if a > max_abs {
            max_abs = a;
        }
        if (prev < 0 && cur >= 0) || (prev >= 0 && cur < 0) {
            crossings += 1;
        }
        prev = cur;
    }
    // Reject near-silence buffers.
    if max_abs < 64 || crossings < 2 {
        return None;
    }
    // 2 zero crossings per full wave cycle: freq ≈ crossings * sample_rate / (2 * frames)
    let est = (crossings * (sample_rate_hz as u64)) / ((frames as u64) * 2);
    let clamped = est.clamp(MIN_FREQ_HZ as u64, MAX_FREQ_HZ as u64) as u32;
    Some(clamped)
}

impl<I: PcSpeakerIo> AudioDevice for PcSpeaker<I> {
    fn info(&self) -> AudioDeviceInfo {
        AudioDeviceInfo {
            name: String::from("PC Speaker (Legacy PIT Ch2)"),
            codec_name: String::from("8254 PIT / Port 0x61"),
            vendor_id: 0x0000,
            device_id: 0x0061,
            sample_rate_hz: 8_000,
            channels: 1,
            muted: self.muted,
            volume_percent: self.volume_percent,
        }
    }

    fn play_pcm_i16(
        &mut self,
        samples: &[i16],
        sample_rate_hz: u32,
        channels: u8,
    ) -> Result<(), HalError> {
        if channels == 0 || channels > 2 || sample_rate_hz == 0 {
            return Err(HalError::InvalidParam);
        }
        if samples.is_empty() || self.muted || self.volume_percent == 0 {
            self.silence();
            return Ok(());
        }
        let frames = samples.len() / (channels as usize);
        let raw_ms = ((frames as u64) * 1000 / (sample_rate_hz as u64)) as u32;
        let dur_ms = raw_ms.clamp(15, 350);
        let freq = estimate_dominant_freq_hz(samples, sample_rate_hz, channels).unwrap_or(660);
        self.play_tone(freq, dur_ms)
    }

    fn play_tone(&mut self, freq_hz: u32, duration_ms: u32) -> Result<(), HalError> {
        if duration_ms == 0 {
            return Ok(());
        }
        if freq_hz == 0 || self.muted || self.volume_percent == 0 {
            self.silence();
            return Ok(());
        }
        self.beep_on(freq_hz)?;
        self.io.delay_ms(duration_ms);
        self.silence();
        Ok(())
    }

    fn set_volume(&mut self, percent: u8) -> Result<(), HalError> {
        self.volume_percent = percent.min(100);
        if self.volume_percent == 0 {
            self.stop();
        }
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), HalError> {
        self.muted = muted;
        if muted {
            self.stop();
        }
        Ok(())
    }
}
