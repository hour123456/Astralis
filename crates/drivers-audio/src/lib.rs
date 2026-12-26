//! Native Rust Audio Subsystem for Astralis OS.
//!
//! Zero external crates, `#![cfg_attr(not(test), no_std)]` compatible for both bare-metal
//! `x86_64-unknown-none` and Linux host unit tests.
//!
//! Subsystems:
//! - [`hda`]: Native Intel High Definition Audio (`PCI 04:03`) BAR0 MMIO driver with
//!   `GCAP` capability decode, `GCTL.CRST` reset, 15-slot `STATESTS` codec discovery,
//!   contiguous DMA CORB/RIRB verb rings (plus Immediate Command fallback), Realtek / QEMU /
//!   HDMI codec identification, AFG/DAC/Pin path setup, and 48 kHz 16-bit stereo BDL streaming.
//! - [`pcspkr`]: Legacy 8254 PIT Channel 2 (`0x43`/`0x42`) + Port `0x61` PC Speaker fallback
//!   driver for system alert beeps when no HDA codec is attached.
//! - [`synth`]: Deterministic zero-float fixed-point 48 kHz 16-bit stereo procedural PCM
//!   synthesizer (Startup Chime, UI click, window chime, error tone, update-ready chime).
//! - [`AudioManager`]: Unified manager exposing discovered devices, master mute/volume control,
//!   and non-blocking chime playback driven from the system tick loop.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod hda;
mod io;
pub mod pcspkr;
pub mod synth;

use alloc::boxed::Box;
use alloc::vec::Vec;

pub use astralis_abi::{AudioDevice, AudioDeviceInfo, HalError};
use drivers_platform::pci::PciDevice;
use kernel_arch as _;
use kernel_mm as _;

pub use hda::{
    is_hda_pci_device, BdlEntry, CodecInfo, Gcap, HdaController, HdaDmaBuffers, HdaMmio,
    OutputAmpCaps, PhysHdaMmio, PinConfigDefault, RingSize, RirbEntry, SampleBits, StreamFormat,
    VerbTransport,
};
pub use pcspkr::{pit_divisor_for_freq, HardwarePcSpeakerIo, PcSpeaker, PcSpeakerIo};
pub use synth::{
    peak_abs_i16, rms_i16, scale_pcm_i16, scale_sample_i16, synthesize_effect, synthesize_tone,
    AdsrEnvelope, SoundEffect, CHANNELS, MAX_SAFE_PEAK, SAMPLE_RATE_HZ,
};

/// Result of arming a non-blocking effect on a [`ManagedAudioDevice`].
pub enum AsyncStartMode {
    /// Device is streaming queued 48 kHz stereo PCM samples via cyclic DMA.
    PcmStream {
        samples: Vec<i16>,
        cursor: usize,
        tail_silence_bytes: usize,
    },
    /// Device is driving a non-blocking timed note sequence (e.g. legacy PC Speaker).
    TimedNotes,
}

/// Extension trait allowing [`AudioManager`] to drive both blocking [`AudioDevice`] operations
/// and non-blocking DMA / note-sequencer playback uniformly across HDA, PC Speaker, and mock devices.
pub trait ManagedAudioDevice: AudioDevice + Send {
    /// Returns `true` if this backend is an Intel HD Audio controller.
    fn is_hda(&self) -> bool {
        false
    }

    /// Returns `true` if the backend has an active playable output (codec or speaker).
    fn is_output_ready(&self) -> bool {
        true
    }

    /// Arms non-blocking playback of a built-in [`SoundEffect`].
    fn start_effect_async(
        &mut self,
        effect: SoundEffect,
        now_ms: u64,
    ) -> Result<AsyncStartMode, HalError>;

    /// Arms non-blocking playback of arbitrary 48 kHz 16-bit interleaved stereo PCM.
    fn start_pcm_async(&mut self, samples: Vec<i16>, now_ms: u64)
        -> Result<AsyncStartMode, HalError>;

    /// Refills DMA ring buffer slots during non-blocking PCM streaming.
    fn poll_pcm_async(
        &mut self,
        _remaining: &[i16],
        _tail_silence_bytes: &mut usize,
    ) -> (usize, bool) {
        (0, false)
    }

    /// Advances non-blocking timed note playback (PC Speaker).
    fn poll_notes_async(&mut self, _now_ms: u64) -> bool {
        false
    }

    /// Immediately stops any in-flight non-blocking playback.
    fn stop_async(&mut self) {}
}

impl<M: HdaMmio> ManagedAudioDevice for HdaController<M> {
    fn is_hda(&self) -> bool {
        true
    }

    fn is_output_ready(&self) -> bool {
        self.has_codec() && self.ring_bytes() > 0
    }

    fn start_effect_async(
        &mut self,
        effect: SoundEffect,
        now_ms: u64,
    ) -> Result<AsyncStartMode, HalError> {
        let pcm = synth::synthesize_effect(effect);
        self.start_pcm_async(pcm, now_ms)
    }

    fn start_pcm_async(
        &mut self,
        samples: Vec<i16>,
        _now_ms: u64,
    ) -> Result<AsyncStartMode, HalError> {
        if samples.is_empty() {
            return Ok(AsyncStartMode::PcmStream {
                samples,
                cursor: 0,
                tail_silence_bytes: 0,
            });
        }
        let fed = self.start_stream_async(&samples)?;
        let tail_silence_bytes = (samples.len() * 2).min(self.ring_bytes());
        Ok(AsyncStartMode::PcmStream {
            samples,
            cursor: fed,
            tail_silence_bytes,
        })
    }

    fn poll_pcm_async(
        &mut self,
        remaining: &[i16],
        tail_silence_bytes: &mut usize,
    ) -> (usize, bool) {
        self.poll_stream_async(remaining, tail_silence_bytes)
    }

    fn stop_async(&mut self) {
        self.stop_stream();
    }
}

impl<I: PcSpeakerIo> ManagedAudioDevice for PcSpeaker<I> {
    fn is_hda(&self) -> bool {
        false
    }

    fn is_output_ready(&self) -> bool {
        true
    }

    fn start_effect_async(
        &mut self,
        effect: SoundEffect,
        now_ms: u64,
    ) -> Result<AsyncStartMode, HalError> {
        self.start_sequence(effect.fallback_beeps(), now_ms);
        Ok(AsyncStartMode::TimedNotes)
    }

    fn start_pcm_async(
        &mut self,
        samples: Vec<i16>,
        _now_ms: u64,
    ) -> Result<AsyncStartMode, HalError> {
        self.play_pcm_i16(&samples, SAMPLE_RATE_HZ, CHANNELS)?;
        Ok(AsyncStartMode::TimedNotes)
    }

    fn poll_notes_async(&mut self, now_ms: u64) -> bool {
        self.poll_sequence(now_ms)
    }

    fn stop_async(&mut self) {
        self.stop();
    }
}

/// Adapter wrapping any plain `Box<dyn AudioDevice>` into a [`ManagedAudioDevice`].
struct GenericAudioAdapter(Box<dyn AudioDevice>);

impl AudioDevice for GenericAudioAdapter {
    fn info(&self) -> AudioDeviceInfo {
        self.0.info()
    }

    fn play_pcm_i16(
        &mut self,
        samples: &[i16],
        sample_rate_hz: u32,
        channels: u8,
    ) -> Result<(), HalError> {
        self.0.play_pcm_i16(samples, sample_rate_hz, channels)
    }

    fn play_tone(&mut self, freq_hz: u32, duration_ms: u32) -> Result<(), HalError> {
        self.0.play_tone(freq_hz, duration_ms)
    }

    fn set_volume(&mut self, percent: u8) -> Result<(), HalError> {
        self.0.set_volume(percent)
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), HalError> {
        self.0.set_muted(muted)
    }
}

impl ManagedAudioDevice for GenericAudioAdapter {
    fn start_effect_async(
        &mut self,
        effect: SoundEffect,
        _now_ms: u64,
    ) -> Result<AsyncStartMode, HalError> {
        let pcm = synth::synthesize_effect(effect);
        self.0.play_pcm_i16(&pcm, SAMPLE_RATE_HZ, CHANNELS)?;
        Ok(AsyncStartMode::TimedNotes)
    }

    fn start_pcm_async(
        &mut self,
        samples: Vec<i16>,
        _now_ms: u64,
    ) -> Result<AsyncStartMode, HalError> {
        self.0.play_pcm_i16(&samples, SAMPLE_RATE_HZ, CHANNELS)?;
        Ok(AsyncStartMode::TimedNotes)
    }
}

/// Active non-blocking playback state tracked by [`AudioManager`].
enum ActivePlayback {
    Idle,
    PcmStream {
        device_index: usize,
        samples: Vec<i16>,
        cursor: usize,
        tail_silence_bytes: usize,
    },
    TimedNotes {
        device_index: usize,
    },
}

/// High-level Astralis OS Audio Manager coordinating Intel HDA controllers,
/// legacy PC Speaker fallback, master mute/volume control, and non-blocking chime playback.
pub struct AudioManager {
    devices: Vec<Box<dyn ManagedAudioDevice>>,
    active_index: Option<usize>,
    volume_percent: u8,
    muted: bool,
    playback: ActivePlayback,
}

impl Default for AudioManager {
    fn default() -> Self {
        Self::new_empty()
    }
}

impl AudioManager {
    /// Creates an empty [`AudioManager`] with no attached devices (80% volume, unmuted).
    pub const fn new_empty() -> Self {
        Self {
            devices: Vec::new(),
            active_index: None,
            volume_percent: 80,
            muted: false,
            playback: ActivePlayback::Idle,
        }
    }

    /// Creates an [`AudioManager`] containing only the legacy PC Speaker fallback device.
    pub fn new_with_pc_speaker() -> Self {
        let mut mgr = Self::new_empty();
        mgr.add_managed_device(Box::new(PcSpeaker::new()));
        mgr
    }

    /// Discovers all Intel HD Audio (`PCI 04:03`) controllers from `pci_devices`, initializes
    /// their BAR0 MMIO & codec paths, and appends the legacy PC Speaker fallback device.
    ///
    /// Automatically selects the first Intel HDA controller with an active audio codec as the
    /// primary output device, falling back to the legacy PC Speaker when no HDA codec is attached.
    pub fn discover(pci_devices: &[PciDevice], hhdm_offset: u64) -> Self {
        let mut mgr = Self::new_empty();

        for dev in pci_devices {
            if !is_hda_pci_device(dev) {
                continue;
            }
            if let Ok(hda_ctrl) = HdaController::probe_pci(dev, hhdm_offset) {
                mgr.add_managed_device(Box::new(hda_ctrl));
            }
        }

        // Always attach the legacy PC Speaker so alert beeps work even without an HDA codec.
        mgr.add_managed_device(Box::new(PcSpeaker::new()));
        mgr
    }

    /// Registers a concrete [`ManagedAudioDevice`] (`HdaController`, `PcSpeaker`, etc.)
    /// and updates the active device selection prioritizing ready Intel HDA controllers.
    pub fn add_managed_device(&mut self, mut dev: Box<dyn ManagedAudioDevice>) -> usize {
        let _ = dev.set_volume(self.volume_percent);
        let _ = dev.set_muted(self.muted);
        let new_is_hda = dev.is_hda();
        let new_ready = dev.is_output_ready();
        let idx = self.devices.len();
        self.devices.push(dev);

        let should_select = match self.active_index {
            None => true,
            Some(cur_idx) => {
                let cur = &self.devices[cur_idx];
                let cur_ready_hda = cur.is_hda() && cur.is_output_ready();
                let new_ready_hda = new_is_hda && new_ready;
                if new_ready_hda && !cur_ready_hda {
                    true
                } else {
                    !cur.is_output_ready() && new_ready
                }
            }
        };
        if should_select {
            self.active_index = Some(idx);
        }
        idx
    }

    /// Registers any custom [`AudioDevice`] implementation.
    pub fn add_device(&mut self, dev: Box<dyn AudioDevice>) -> usize {
        self.add_managed_device(Box::new(GenericAudioAdapter(dev)))
    }

    /// Total number of discovered/registered audio devices.
    #[inline]
    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    /// Returns `true` if at least one audio device is registered.
    #[inline]
    pub fn has_audio(&self) -> bool {
        !self.devices.is_empty()
    }

    /// Returns `true` if an Intel HD Audio controller with a playable codec is present.
    pub fn has_hda(&self) -> bool {
        self.devices
            .iter()
            .any(|d| d.is_hda() && d.is_output_ready())
    }

    /// Returns metadata for all discovered audio devices (for `HardwareInventory` / Device Manager).
    pub fn devices(&self) -> Vec<AudioDeviceInfo> {
        self.devices.iter().map(|d| d.info()).collect()
    }

    /// Returns the index of the currently selected primary output device.
    #[inline]
    pub const fn active_device_index(&self) -> Option<usize> {
        self.active_index
    }

    /// Returns metadata for the currently active output device.
    pub fn active_device_info(&self) -> Option<AudioDeviceInfo> {
        self.active_index
            .and_then(|i| self.devices.get(i))
            .map(|d| d.info())
    }

    /// Selects the active output device by index, stopping any in-flight playback first.
    pub fn select_device(&mut self, index: usize) -> Result<(), HalError> {
        if index >= self.devices.len() {
            return Err(HalError::OutOfBounds);
        }
        self.stop_playback();
        self.active_index = Some(index);
        Ok(())
    }

    /// Returns the master volume percentage (`0..=100`).
    #[inline]
    pub const fn volume(&self) -> u8 {
        self.volume_percent
    }

    /// Sets the master volume (`0..=100`) across all registered audio devices.
    pub fn set_volume(&mut self, percent: u8) -> Result<(), HalError> {
        let clamped = percent.min(100);
        self.volume_percent = clamped;
        for dev in &mut self.devices {
            dev.set_volume(clamped)?;
        }
        if clamped == 0 {
            self.stop_playback();
        }
        Ok(())
    }

    /// Returns `true` if audio output is currently muted.
    #[inline]
    pub const fn is_muted(&self) -> bool {
        self.muted
    }

    /// Sets master mute state across all registered audio devices.
    pub fn set_muted(&mut self, muted: bool) -> Result<(), HalError> {
        self.muted = muted;
        for dev in &mut self.devices {
            dev.set_muted(muted)?;
        }
        if muted {
            self.stop_playback();
        }
        Ok(())
    }

    /// Toggles master mute state and returns the new muted state.
    pub fn toggle_mute(&mut self) -> Result<bool, HalError> {
        let next = !self.muted;
        self.set_muted(next)?;
        Ok(next)
    }

    /// Returns `true` if a non-blocking chime or PCM stream is currently playing.
    #[inline]
    pub const fn is_playing(&self) -> bool {
        !matches!(self.playback, ActivePlayback::Idle)
    }

    /// Returns the number of queued PCM samples waiting to be fed into DMA.
    pub fn pending_samples(&self) -> usize {
        match &self.playback {
            ActivePlayback::PcmStream {
                samples, cursor, ..
            } => samples.len().saturating_sub(*cursor),
            _ => 0,
        }
    }

    /// Immediately stops any active non-blocking playback and silences the device.
    pub fn stop_playback(&mut self) {
        let prev = core::mem::replace(&mut self.playback, ActivePlayback::Idle);
        match prev {
            ActivePlayback::PcmStream { device_index, .. }
            | ActivePlayback::TimedNotes { device_index } => {
                if let Some(dev) = self.devices.get_mut(device_index) {
                    dev.stop_async();
                }
            }
            ActivePlayback::Idle => {}
        }
    }

    /// Non-blocking trigger for any built-in [`SoundEffect`] using current system uptime.
    ///
    /// Returns immediately after arming the HDA cyclic DMA stream (or PC Speaker timer sequence).
    /// Call [`AudioManager::poll_playback`] from the main event/timer loop to stream subsequent
    /// DMA buffers or silence the PC Speaker once finished.
    pub fn trigger_effect(&mut self, effect: SoundEffect) -> Result<(), HalError> {
        self.trigger_effect_at(effect, io::uptime_ms())
    }

    /// Non-blocking trigger for a built-in [`SoundEffect`] at explicit timestamp `now_ms`.
    pub fn trigger_effect_at(&mut self, effect: SoundEffect, now_ms: u64) -> Result<(), HalError> {
        let Some(active_idx) = self.active_index else {
            return Err(HalError::NoDevice);
        };
        self.stop_playback();
        if self.muted || self.volume_percent == 0 {
            return Ok(());
        }

        // Try active device first; if an HDA device lacks DMA/codec, fall back to a ready backup device.
        let target_idx = if self.devices[active_idx].is_output_ready() {
            active_idx
        } else if let Some(fallback_idx) = self.devices.iter().position(|d| d.is_output_ready()) {
            fallback_idx
        } else {
            active_idx
        };

        let mode = match self.devices[target_idx].start_effect_async(effect, now_ms) {
            Ok(m) => m,
            Err(err) => {
                if let Some(fallback_idx) = self
                    .devices
                    .iter()
                    .enumerate()
                    .find(|&(i, d)| i != target_idx && d.is_output_ready())
                    .map(|(i, _)| i)
                {
                    let m = self.devices[fallback_idx].start_effect_async(effect, now_ms)?;
                    self.install_playback(fallback_idx, m);
                    return Ok(());
                }
                return Err(err);
            }
        };

        self.install_playback(target_idx, mode);
        Ok(())
    }

    /// Non-blocking trigger for arbitrary 48 kHz 16-bit interleaved stereo PCM samples.
    pub fn trigger_pcm_async(&mut self, samples: Vec<i16>) -> Result<(), HalError> {
        self.trigger_pcm_async_at(samples, io::uptime_ms())
    }

    /// Non-blocking trigger for 48 kHz stereo PCM at explicit timestamp `now_ms`.
    pub fn trigger_pcm_async_at(&mut self, samples: Vec<i16>, now_ms: u64) -> Result<(), HalError> {
        let Some(active_idx) = self.active_index else {
            return Err(HalError::NoDevice);
        };
        self.stop_playback();
        if self.muted || self.volume_percent == 0 || samples.is_empty() {
            return Ok(());
        }

        let mode = self.devices[active_idx].start_pcm_async(samples, now_ms)?;
        self.install_playback(active_idx, mode);
        Ok(())
    }

    fn install_playback(&mut self, device_index: usize, mode: AsyncStartMode) {
        self.playback = match mode {
            AsyncStartMode::PcmStream {
                samples,
                cursor,
                tail_silence_bytes,
            } => {
                if samples.is_empty() && tail_silence_bytes == 0 {
                    ActivePlayback::Idle
                } else {
                    ActivePlayback::PcmStream {
                        device_index,
                        samples,
                        cursor,
                        tail_silence_bytes,
                    }
                }
            }
            AsyncStartMode::TimedNotes => ActivePlayback::TimedNotes { device_index },
        };
    }

    /// Non-blocking convenience trigger for the **Astralis Startup Chime**.
    pub fn trigger_startup_chime(&mut self) -> Result<(), HalError> {
        self.trigger_effect(SoundEffect::StartupChime)
    }

    /// Non-blocking convenience trigger for the glassy UI click sound.
    pub fn trigger_ui_click(&mut self) -> Result<(), HalError> {
        self.trigger_effect(SoundEffect::UiClick)
    }

    /// Non-blocking convenience trigger for the Aero window open/notification chime.
    pub fn trigger_window_chime(&mut self) -> Result<(), HalError> {
        self.trigger_effect(SoundEffect::WindowChime)
    }

    /// Non-blocking convenience trigger for the Aero error tone.
    pub fn trigger_error_tone(&mut self) -> Result<(), HalError> {
        self.trigger_effect(SoundEffect::ErrorTone)
    }

    /// Non-blocking convenience trigger for the A/B update-ready chime.
    pub fn trigger_update_ready(&mut self) -> Result<(), HalError> {
        self.trigger_effect(SoundEffect::UpdateReady)
    }

    /// Advances active non-blocking playback (HDA DMA refill or PC Speaker note timer).
    ///
    /// Call periodically from the kernel tick / desktop event loop. Returns `true` while
    /// audio playback is still active, `false` once finished and idle.
    pub fn poll_playback(&mut self, now_ms: u64) -> bool {
        let still_active = match &mut self.playback {
            ActivePlayback::Idle => return false,
            ActivePlayback::PcmStream {
                device_index,
                samples,
                cursor,
                tail_silence_bytes,
            } => {
                let idx = *device_index;
                if let Some(dev) = self.devices.get_mut(idx) {
                    let rem = if *cursor < samples.len() {
                        &samples[*cursor..]
                    } else {
                        &[]
                    };
                    let (fed, playing) = dev.poll_pcm_async(rem, tail_silence_bytes);
                    *cursor = (*cursor + fed).min(samples.len());
                    playing
                } else {
                    false
                }
            }
            ActivePlayback::TimedNotes { device_index } => {
                let idx = *device_index;
                if let Some(dev) = self.devices.get_mut(idx) {
                    dev.poll_notes_async(now_ms)
                } else {
                    false
                }
            }
        };

        if !still_active {
            self.playback = ActivePlayback::Idle;
        }
        still_active
    }

    /// Plays a blocking tone on the active output device.
    pub fn play_tone_blocking(&mut self, freq_hz: u32, duration_ms: u32) -> Result<(), HalError> {
        let Some(idx) = self.active_index else {
            return Err(HalError::NoDevice);
        };
        self.stop_playback();
        self.devices[idx].play_tone(freq_hz, duration_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::mem::size_of;

    // ========================================================================
    // Test Doubles: Aligned DMA Backing Buffer, Simulated HDA MMIO + Codecs,
    // and Simulated PIT/Port 0x61 PC Speaker I/O
    // ========================================================================

    struct AlignedDmaBacking {
        _storage: Vec<u8>,
        base_ptr: *mut u8,
        size: usize,
    }

    impl AlignedDmaBacking {
        fn new(size: usize) -> Self {
            let align = 4096usize;
            let mut storage = vec![0u8; size + align];
            let raw = storage.as_mut_ptr() as usize;
            let aligned = (raw + align - 1) & !(align - 1);
            Self {
                _storage: storage,
                base_ptr: aligned as *mut u8,
                size,
            }
        }

        fn addr(&self) -> u64 {
            self.base_ptr as u64
        }

        fn as_slice(&self) -> &[u8] {
            unsafe { core::slice::from_raw_parts(self.base_ptr, self.size) }
        }

        fn read_i16(&self, byte_off: usize) -> i16 {
            let s = self.as_slice();
            i16::from_le_bytes([s[byte_off], s[byte_off + 1]])
        }
    }

    #[derive(Clone)]
    struct MockCodec {
        cad: u8,
        vendor_id: u16,
        device_id: u16,
        revision_id: u32,
        dac_nid: u8,
        mixer_nid: Option<u8>,
        pin_nid: u8,
        dac_amp_caps: u32,
        mixer_amp_caps: u32,
        pin_amp_caps: u32,
        pin_caps: u32,
        pin_config_default: u32,
        last_stream_format: u16,
        last_converter_ctl: u8,
        last_pin_ctl: u8,
        last_eapd: u8,
        last_dac_amp: u16,
        last_mixer_out_amp: u16,
        last_mixer_in_amp: u16,
        last_pin_amp: u16,
        verbs_received: Vec<u32>,
    }

    impl MockCodec {
        fn realtek_alc892(cad: u8) -> Self {
            Self {
                cad,
                vendor_id: 0x10EC,
                device_id: 0x0892,
                revision_id: 0x0010_0302,
                dac_nid: 0x02,
                mixer_nid: Some(0x0C),
                pin_nid: 0x14,
                // MuteCapable(bit 31) | StepSize=3 (1dB) | NumSteps=64 (0x40) | Offset=64 (0x40)
                dac_amp_caps: (1u32 << 31) | (3u32 << 16) | (64u32 << 8) | 64,
                // Mixer unity 0 dB at step 31 (NumSteps=31, Offset=31)
                mixer_amp_caps: (1u32 << 31) | (5u32 << 16) | (31u32 << 8) | 31,
                // MuteCapable(bit 31) | Fixed gain (0 steps)
                pin_amp_caps: 1u32 << 31,
                // Output capable (bit 4) | Headphone drive (bit 3) | EAPD (bit 16)
                pin_caps: (1 << 4) | (1 << 3) | (1 << 16),
                // Jack (0b00) | Line Out (0x0) | Assoc 1 | Seq 0
                pin_config_default: 0x0101_4010,
                last_stream_format: 0,
                last_converter_ctl: 0,
                last_pin_ctl: 0,
                last_eapd: 0,
                last_dac_amp: 0,
                last_mixer_out_amp: 0,
                last_mixer_in_amp: 0,
                last_pin_amp: 0,
                verbs_received: Vec::new(),
            }
        }

        fn qemu_hda_duplex(cad: u8) -> Self {
            Self {
                cad,
                vendor_id: 0x1AF4,
                device_id: 0x0022,
                revision_id: 0x0010_0100,
                dac_nid: 0x02,
                mixer_nid: None,
                pin_nid: 0x03,
                dac_amp_caps: (1u32 << 31) | (3u32 << 16) | (74u32 << 8) | 74,
                mixer_amp_caps: 0,
                pin_amp_caps: 0,
                pin_caps: 1 << 4,
                pin_config_default: 0x0101_4010,
                last_stream_format: 0,
                last_converter_ctl: 0,
                last_pin_ctl: 0,
                last_eapd: 0,
                last_dac_amp: 0,
                last_mixer_out_amp: 0,
                last_mixer_in_amp: 0,
                last_pin_amp: 0,
                verbs_received: Vec::new(),
            }
        }

        fn fixed_gain_codec(cad: u8) -> Self {
            Self {
                cad,
                vendor_id: 0x8086,
                device_id: 0x280B,
                revision_id: 0x0010_0000,
                dac_nid: 0x02,
                mixer_nid: None,
                pin_nid: 0x03,
                dac_amp_caps: 0, // No hardware amp steps -> forces software PCM scaling!
                mixer_amp_caps: 0,
                pin_amp_caps: 0,
                pin_caps: 1 << 4,
                pin_config_default: 0x0101_4010,
                last_stream_format: 0,
                last_converter_ctl: 0,
                last_pin_ctl: 0,
                last_eapd: 0,
                last_dac_amp: 0,
                last_mixer_out_amp: 0,
                last_mixer_in_amp: 0,
                last_pin_amp: 0,
                verbs_received: Vec::new(),
            }
        }

        fn handle_verb(&mut self, verb: u32) -> u32 {
            self.verbs_received.push(verb);
            let nid = ((verb >> 20) & 0xFF) as u8;
            let verb_4 = ((verb >> 16) & 0x0F) as u8;
            let verb_12 = ((verb >> 8) & 0xFFF) as u16;
            let param_8 = (verb & 0xFF) as u8;
            let payload_16 = (verb & 0xFFFF) as u16;

            if verb_4 == hda::verbs::SET_STREAM_FORMAT && nid == self.dac_nid {
                self.last_stream_format = payload_16;
                return 0;
            }
            if verb_4 == hda::verbs::SET_AMP_GAIN_MUTE {
                if nid == self.dac_nid {
                    self.last_dac_amp = payload_16;
                } else if Some(nid) == self.mixer_nid {
                    if (payload_16 & (1 << 15)) != 0 {
                        self.last_mixer_out_amp = payload_16;
                    }
                    if (payload_16 & (1 << 14)) != 0 {
                        self.last_mixer_in_amp = payload_16;
                    }
                } else if nid == self.pin_nid {
                    self.last_pin_amp = payload_16;
                }
                return 0;
            }

            match verb_12 {
                hda::verbs::GET_PARAMETER => match (nid, param_8) {
                    (0, hda::verbs::PARAM_VENDOR_ID) => {
                        ((self.vendor_id as u32) << 16) | (self.device_id as u32)
                    }
                    (0, hda::verbs::PARAM_REVISION_ID) => self.revision_id,
                    (0, hda::verbs::PARAM_SUBORDINATE_NODE_COUNT) => (1u32 << 16) | 1, // AFG at NID 1
                    (1, hda::verbs::PARAM_FUNCTION_GROUP_TYPE) => hda::verbs::FG_TYPE_AUDIO as u32,
                    (1, hda::verbs::PARAM_SUBORDINATE_NODE_COUNT) => (2u32 << 16) | 0x14, // NIDs 2..=0x15
                    (1, hda::verbs::PARAM_OUT_AMP_CAPS) => self.dac_amp_caps,
                    (n, hda::verbs::PARAM_AUDIO_WIDGET_CAPS) if n == self.dac_nid => {
                        let out_amp = if self.dac_amp_caps != 0 {
                            (1 << 2) | (1 << 3)
                        } else {
                            0
                        };
                        ((hda::verbs::WIDGET_AUDIO_OUTPUT as u32) << 20) | out_amp | 1
                    }
                    (n, hda::verbs::PARAM_AUDIO_WIDGET_CAPS) if Some(n) == self.mixer_nid => {
                        ((hda::verbs::WIDGET_AUDIO_MIXER as u32) << 20)
                            | (1 << 3)
                            | (1 << 2)
                            | (1 << 1)
                            | 1
                    }
                    (n, hda::verbs::PARAM_AUDIO_WIDGET_CAPS) if n == self.pin_nid => {
                        let out_amp = if self.pin_amp_caps != 0 {
                            (1 << 2) | (1 << 3)
                        } else {
                            0
                        };
                        ((hda::verbs::WIDGET_PIN_COMPLEX as u32) << 20) | out_amp | 1
                    }
                    (n, hda::verbs::PARAM_PIN_CAPS) if n == self.pin_nid => self.pin_caps,
                    (n, hda::verbs::PARAM_OUT_AMP_CAPS) if n == self.dac_nid => self.dac_amp_caps,
                    (n, hda::verbs::PARAM_OUT_AMP_CAPS) if Some(n) == self.mixer_nid => {
                        self.mixer_amp_caps
                    }
                    (n, hda::verbs::PARAM_IN_AMP_CAPS) if Some(n) == self.mixer_nid => {
                        self.mixer_amp_caps
                    }
                    (n, hda::verbs::PARAM_OUT_AMP_CAPS) if n == self.pin_nid => self.pin_amp_caps,
                    (n, hda::verbs::PARAM_CONN_LIST_LEN) if n == self.pin_nid => 1,
                    (n, hda::verbs::PARAM_CONN_LIST_LEN) if Some(n) == self.mixer_nid => 1,
                    _ => 0,
                },
                hda::verbs::GET_CONFIG_DEFAULT if nid == self.pin_nid => self.pin_config_default,
                hda::verbs::GET_CONNECTION_LIST_ENTRY if nid == self.pin_nid => {
                    self.mixer_nid.unwrap_or(self.dac_nid) as u32
                }
                hda::verbs::GET_CONNECTION_LIST_ENTRY if Some(nid) == self.mixer_nid => {
                    self.dac_nid as u32
                }
                hda::verbs::SET_CONVERTER_CONTROL if nid == self.dac_nid => {
                    self.last_converter_ctl = param_8;
                    0
                }
                hda::verbs::SET_PIN_WIDGET_CONTROL if nid == self.pin_nid => {
                    self.last_pin_ctl = param_8;
                    0
                }
                hda::verbs::SET_EAPD_BTL if nid == self.pin_nid => {
                    self.last_eapd = param_8;
                    0
                }
                _ => 0,
            }
        }
    }

    struct MockHdaMmio {
        regs: [u8; 0x400],
        codecs: Vec<MockCodec>,
        statests_on_reset: u16,
        corb_rp: usize,
        rirb_wp: usize,
        inject_unsolicited_once: bool,
    }

    impl MockHdaMmio {
        fn new(gcap: Gcap, codecs: Vec<MockCodec>) -> Self {
            let mut regs = [0u8; 0x400];
            let mut statests = 0u16;
            for c in &codecs {
                statests |= 1u16 << c.cad;
            }
            let g = gcap.to_raw().to_le_bytes();
            regs[hda::regs::GCAP] = g[0];
            regs[hda::regs::GCAP + 1] = g[1];
            regs[hda::regs::VMIN] = 0;
            regs[hda::regs::VMAJ] = 1;
            // Support 256-entry CORB and RIRB rings (capability bit 6 = 0x40).
            regs[hda::regs::CORBSIZE] = 0x42;
            regs[hda::regs::RIRBSIZE] = 0x42;

            Self {
                regs,
                codecs,
                statests_on_reset: statests,
                corb_rp: 0,
                rirb_wp: 0,
                inject_unsolicited_once: false,
            }
        }

        fn set_lpib(&mut self, sd_offset: usize, lpib: u32) {
            self.regs[sd_offset + hda::regs::SD_LPIB..sd_offset + hda::regs::SD_LPIB + 4]
                .copy_from_slice(&lpib.to_le_bytes());
        }

        fn dispatch_verb(&mut self, verb: u32) -> (u32, u32) {
            let cad = ((verb >> 28) & 0x0F) as u8;
            if let Some(codec) = self.codecs.iter_mut().find(|c| c.cad == cad) {
                (codec.handle_verb(verb), cad as u32)
            } else {
                (0, cad as u32)
            }
        }

        fn corb_base(&self) -> u64 {
            let lo = self.read_u32(hda::regs::CORBLBASE) as u64;
            let hi = self.read_u32(hda::regs::CORBUBASE) as u64;
            (hi << 32) | lo
        }

        fn rirb_base(&self) -> u64 {
            let lo = self.read_u32(hda::regs::RIRBLBASE) as u64;
            let hi = self.read_u32(hda::regs::RIRBUBASE) as u64;
            (hi << 32) | lo
        }

        fn process_corb(&mut self, new_wp: usize) {
            let corb_base = self.corb_base();
            let rirb_base = self.rirb_base();
            if corb_base == 0 || rirb_base == 0 {
                return;
            }
            while self.corb_rp != new_wp {
                self.corb_rp = (self.corb_rp + 1) % 256;
                let verb =
                    unsafe { core::ptr::read_volatile((corb_base + (self.corb_rp * 4) as u64) as *const u32) };

                // Optionally inject an unsolicited event before the solicited response to test filtering!
                if self.inject_unsolicited_once {
                    self.inject_unsolicited_once = false;
                    self.rirb_wp = (self.rirb_wp + 1) % 256;
                    unsafe {
                        let ptr = (rirb_base + (self.rirb_wp * 8) as u64) as *mut u32;
                        core::ptr::write_volatile(ptr, 0xDEAD_BEEF);
                        core::ptr::write_volatile(ptr.add(1), (1 << 4) | 0); // UNSOL bit set
                    }
                }

                let (resp, resp_ex) = self.dispatch_verb(verb);
                self.rirb_wp = (self.rirb_wp + 1) % 256;
                unsafe {
                    let ptr = (rirb_base + (self.rirb_wp * 8) as u64) as *mut u32;
                    core::ptr::write_volatile(ptr, resp);
                    core::ptr::write_volatile(ptr.add(1), resp_ex);
                }
                let wp_bytes = (self.rirb_wp as u16).to_le_bytes();
                self.regs[hda::regs::RIRBWP] = wp_bytes[0];
                self.regs[hda::regs::RIRBWP + 1] = wp_bytes[1];
                self.regs[hda::regs::RIRBSTS] |= hda::regs::RIRBSTS_RINTFL;
            }
        }
    }

    impl HdaMmio for MockHdaMmio {
        fn read_u8(&self, offset: usize) -> u8 {
            self.regs[offset]
        }

        fn read_u16(&self, offset: usize) -> u16 {
            u16::from_le_bytes([self.regs[offset], self.regs[offset + 1]])
        }

        fn read_u32(&self, offset: usize) -> u32 {
            u32::from_le_bytes([
                self.regs[offset],
                self.regs[offset + 1],
                self.regs[offset + 2],
                self.regs[offset + 3],
            ])
        }

        fn write_u8(&mut self, offset: usize, value: u8) {
            if offset == hda::regs::RIRBSTS || offset == hda::regs::CORBSTS {
                self.regs[offset] &= !value;
                return;
            }
            self.regs[offset] = value;
        }

        fn write_u16(&mut self, offset: usize, value: u16) {
            if offset == hda::regs::STATESTS {
                let cur = self.read_u16(offset) & !value;
                self.regs[offset..offset + 2].copy_from_slice(&cur.to_le_bytes());
                return;
            }
            if offset == hda::regs::CORBRP {
                if (value & hda::regs::CORBRP_RST) != 0 {
                    self.corb_rp = 0;
                    self.regs[offset..offset + 2]
                        .copy_from_slice(&hda::regs::CORBRP_RST.to_le_bytes());
                } else {
                    self.regs[offset..offset + 2].copy_from_slice(&0u16.to_le_bytes());
                }
                return;
            }
            if offset == hda::regs::RIRBWP {
                if (value & hda::regs::RIRBWP_RST) != 0 {
                    self.rirb_wp = 0;
                    self.regs[offset..offset + 2].copy_from_slice(&0u16.to_le_bytes());
                }
                return;
            }
            if offset == hda::regs::ICIS {
                let mut cur = self.read_u16(offset);
                if (value & hda::regs::ICIS_IRV) != 0 {
                    cur &= !hda::regs::ICIS_IRV;
                }
                if (value & hda::regs::ICIS_ICB) != 0 {
                    let verb = self.read_u32(hda::regs::ICOI);
                    let (resp, _) = self.dispatch_verb(verb);
                    self.regs[hda::regs::ICII..hda::regs::ICII + 4]
                        .copy_from_slice(&resp.to_le_bytes());
                    cur = (cur & !hda::regs::ICIS_ICB) | hda::regs::ICIS_IRV;
                }
                self.regs[offset..offset + 2].copy_from_slice(&cur.to_le_bytes());
                return;
            }

            self.regs[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
            if offset == hda::regs::CORBWP
                && (self.regs[hda::regs::CORBCTL] & hda::regs::CORBCTL_RUN) != 0
            {
                self.process_corb((value & 0xFF) as usize);
            }
        }

        fn write_u32(&mut self, offset: usize, value: u32) {
            let prev_gctl = self.read_u32(hda::regs::GCTL);
            self.regs[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            if offset == hda::regs::GCTL {
                // Rising edge on GCTL.CRST triggers codec enumeration into STATESTS.
                if (prev_gctl & hda::regs::GCTL_CRST) == 0 && (value & hda::regs::GCTL_CRST) != 0 {
                    self.regs[hda::regs::STATESTS..hda::regs::STATESTS + 2]
                        .copy_from_slice(&self.statests_on_reset.to_le_bytes());
                }
            }
        }
    }

    struct MockPcSpeakerIo {
        port61: u8,
        writes: Vec<(u16, u8)>,
        delayed_ms: u32,
    }

    impl MockPcSpeakerIo {
        fn new(initial_port61: u8) -> Self {
            Self {
                port61: initial_port61,
                writes: Vec::new(),
                delayed_ms: 0,
            }
        }
    }

    impl PcSpeakerIo for MockPcSpeakerIo {
        fn read_port(&self, port: u16) -> u8 {
            if port == pcspkr::SPEAKER_CTRL_PORT {
                self.port61
            } else {
                0
            }
        }

        fn write_port(&mut self, port: u16, value: u8) {
            self.writes.push((port, value));
            if port == pcspkr::SPEAKER_CTRL_PORT {
                self.port61 = value;
            }
        }

        fn delay_ms(&mut self, ms: u32) {
            self.delayed_ms = self.delayed_ms.saturating_add(ms);
        }
    }

    // ========================================================================
    // 1. Intel HDA Register, StreamFormat, Verb & Codec DB Unit Tests
    // ========================================================================

    #[test]
    fn hda_gcap_stream_format_ring_size_and_abi_layouts() {
        assert_eq!(size_of::<BdlEntry>(), 16);
        assert_eq!(size_of::<RirbEntry>(), 8);

        // Intel ICH9 / PCH typical GCAP: OSS=4, ISS=4, BSS=0, NSDO=0 (1 SDO), 64OK=true -> 0x4401
        let gcap = Gcap::from_raw(0x4401);
        assert_eq!(gcap.oss, 4);
        assert_eq!(gcap.iss, 4);
        assert_eq!(gcap.bss, 0);
        assert_eq!(gcap.sdo_count(), 1);
        assert!(gcap.addr_64bit);
        assert_eq!(gcap.total_streams(), 8);
        assert_eq!(gcap.to_raw(), 0x4401);
        // Output stream 0 sits right after 4 input streams: 0x80 + 4 * 0x20 = 0x100
        assert_eq!(gcap.first_output_stream_offset(), Some((0x100, false)));

        // Controller with only bidirectional streams (ISS=2, OSS=0, BSS=3, NSDO=2 -> 4 SDO)
        let gcap_bidir = Gcap {
            oss: 0,
            iss: 2,
            bss: 3,
            nsdo: 2,
            addr_64bit: false,
        };
        let rt = Gcap::from_raw(gcap_bidir.to_raw());
        assert_eq!(rt, gcap_bidir);
        assert_eq!(rt.sdo_count(), 4);
        assert_eq!(rt.first_output_stream_offset(), Some((0xC0, true)));

        // StreamFormat bitfields (Intel HDA Spec Section 3.7.1)
        let fmt48 = StreamFormat::pcm_48khz_16bit_stereo();
        assert_eq!(fmt48.to_raw(), 0x0011);
        assert_eq!(fmt48.sample_rate_hz(), 48_000);
        assert_eq!(fmt48.frame_bytes(), 4);
        assert_eq!(StreamFormat::from_raw(0x0011), Some(fmt48));

        let fmt44 = StreamFormat::from_sample_rate(44_100, SampleBits::Bits16, 2).unwrap();
        assert_eq!(fmt44.to_raw(), 0x4011);
        assert_eq!(fmt44.sample_rate_hz(), 44_100);
        assert_eq!(StreamFormat::from_raw(0x4011), Some(fmt44));

        let fmt96 = StreamFormat::from_sample_rate(96_000, SampleBits::Bits24, 2).unwrap();
        assert_eq!(fmt96.to_raw(), 0x0831);
        assert_eq!(fmt96.sample_rate_hz(), 96_000);
        assert_eq!(fmt96.frame_bytes(), 8);
        assert_eq!(StreamFormat::from_raw(0x0831), Some(fmt96));

        let fmt192 = StreamFormat::from_sample_rate(192_000, SampleBits::Bits32, 8).unwrap();
        assert_eq!(fmt192.sample_rate_hz(), 192_000);
        assert_eq!(fmt192.channels, 8);
        assert_eq!(StreamFormat::from_raw(fmt192.to_raw()), Some(fmt192));

        assert!(StreamFormat::from_sample_rate(12_345, SampleBits::Bits16, 2).is_none());
        assert!(StreamFormat::from_sample_rate(48_000, SampleBits::Bits16, 0).is_none());
        assert!(StreamFormat::from_sample_rate(48_000, SampleBits::Bits16, 17).is_none());

        // RingSize selection from CORBSIZE/RIRBSIZE bits [7:4]
        assert_eq!(RingSize::select_best_from_cap(0x70), Some(RingSize::Entries256));
        assert_eq!(RingSize::select_best_from_cap(0x30), Some(RingSize::Entries16));
        assert_eq!(RingSize::select_best_from_cap(0x10), Some(RingSize::Entries2));
        assert_eq!(RingSize::select_best_from_cap(0x00), None);

        // Verb encoding & OutputAmpCaps math
        assert_eq!(
            hda::encode_verb_12(2, 0x14, hda::verbs::GET_PARAMETER, hda::verbs::PARAM_VENDOR_ID),
            0x214F_0000
        );
        assert_eq!(
            hda::encode_verb_4(0, 0x02, hda::verbs::SET_STREAM_FORMAT, 0x0011),
            0x0022_0011
        );
        let amp_verb = hda::encode_set_amp_gain_mute(0, 2, true, false, true, true, 0, false, 51);
        assert_eq!(amp_verb, 0x0023_B033);
        let amp_mute = hda::encode_set_amp_gain_mute(0, 2, true, false, true, true, 0, true, 0);
        assert_eq!(amp_mute, 0x0023_B080);

        let caps = OutputAmpCaps::from_raw((1u32 << 31) | (3u32 << 16) | (64u32 << 8) | 64);
        assert!(caps.mute_capable);
        assert_eq!(caps.num_steps, 64);
        assert_eq!(caps.volume_to_gain_step(0), 0);
        assert_eq!(caps.volume_to_gain_step(50), 32);
        assert_eq!(caps.volume_to_gain_step(100), 64);

        // Codec Identification Database
        assert!(hda::identify_codec(0x10EC, 0x0892).contains("ALC892"));
        assert!(hda::identify_codec(0x10EC, 0x0887).contains("ALC887"));
        assert!(hda::identify_codec(0x10EC, 0x1220).contains("ALC1220"));
        assert!(hda::identify_codec(0x1AF4, 0x0011).contains("QEMU"));
        assert!(hda::identify_codec(0x1AF4, 0x0022).contains("QEMU"));
        assert!(hda::identify_codec(0x8086, 0x280B).contains("HDMI"));
    }

    #[test]
    fn hda_controller_corb_rirb_codec_discovery_stream_and_dma_streaming() {
        let gcap = Gcap::from_raw(0x4401); // 4 input, 4 output, 64-bit DMA
        let mut mmio = MockHdaMmio::new(
            gcap,
            vec![MockCodec::realtek_alc892(0), MockCodec::qemu_hda_duplex(2)],
        );
        mmio.inject_unsolicited_once = true;

        let ctrl_ram = AlignedDmaBacking::new(4096);
        let pcm_ram = AlignedDmaBacking::new(16 * 1024); // 4 BDL entries x 4 KiB
        let dma = unsafe {
            HdaDmaBuffers {
                ctrl: hda::DmaRegion::from_external(ctrl_ram.addr(), ctrl_ram.addr(), ctrl_ram.size),
                pcm_ring: hda::DmaRegion::from_external(
                    pcm_ram.addr(),
                    pcm_ram.addr(),
                    pcm_ram.size,
                ),
            }
        };

        let mut hda = HdaController::init_with_mmio(
            mmio,
            String::from("Intel 6-Series/C200 High Definition Audio Controller"),
            0x8086,
            0x1C20,
            Some(dma),
        )
        .expect("HDA init should succeed");

        assert_eq!(hda.verb_transport(), VerbTransport::CorbRirb);
        assert_eq!(hda.statests_mask(), (1 << 0) | (1 << 2));
        assert_eq!(hda.codecs().len(), 2);
        assert_eq!(hda.codecs()[0].vendor_id, 0x10EC);
        assert_eq!(hda.codecs()[0].device_id, 0x0892);
        assert!(hda.codecs()[0].name.contains("ALC892"));
        assert_eq!(hda.codecs()[0].afg_nid, Some(0x01));
        assert_eq!(hda.codecs()[0].dac_nid, Some(0x02));
        assert_eq!(hda.codecs()[0].mixer_nid, Some(0x0C));
        assert_eq!(hda.codecs()[0].pin_nid, Some(0x14));
        assert_eq!(hda.codecs()[1].vendor_id, 0x1AF4);
        assert_eq!(hda.codecs()[1].device_id, 0x0022);

        // Verify active codec (slot 0 Realtek ALC892) was programmed cleanly.
        let alc = &hda.mmio().codecs[0];
        assert_eq!(alc.last_stream_format, 0x0011); // 48 kHz 16-bit stereo
        assert_eq!(alc.last_converter_ctl, hda::DEFAULT_OUTPUT_STREAM_TAG << 4);
        assert_eq!(
            alc.last_pin_ctl,
            hda::verbs::PIN_CTL_OUT_EN | hda::verbs::PIN_CTL_HP_EN
        );
        assert_eq!(alc.last_eapd, hda::verbs::EAPD_ENABLE);
        // Initial volume 80% of 64 steps = 51 (0x33), unmuted
        assert_eq!(alc.last_dac_amp & 0xFF, 51);

        // Verify Output Stream Descriptor (offset 0x100) and BDL setup.
        let sd = hda.output_stream_offset().unwrap();
        assert_eq!(sd, 0x100);
        assert_eq!(hda.bdl_entry_count(), 4);
        assert_eq!(hda.ring_bytes(), 16 * 1024);
        assert_eq!(hda.mmio().read_u32(sd + hda::regs::SD_CBL), 16 * 1024);
        assert_eq!(hda.mmio().read_u16(sd + hda::regs::SD_LVI), 3);
        assert_eq!(hda.mmio().read_u16(sd + hda::regs::SD_FMT), 0x0011);
        assert_eq!(
            hda.mmio().read_u8(sd + hda::regs::SD_CTL_HI) >> 4,
            hda::DEFAULT_OUTPUT_STREAM_TAG
        );

        // Volume & mute control verbs on DAC & Pin
        hda.set_volume(50).unwrap();
        assert_eq!(hda.mmio().codecs[0].last_dac_amp & 0xFF, 32);
        hda.set_muted(true).unwrap();
        assert_ne!(hda.mmio().codecs[0].last_dac_amp & 0x80, 0);
        assert_ne!(hda.mmio().codecs[0].last_pin_amp & 0x80, 0);
        hda.set_muted(false).unwrap();
        assert_eq!(hda.mmio().codecs[0].last_dac_amp & 0x80, 0);

        // Non-blocking cyclic DMA streaming across >1 full ring wrap (24 KiB > 16 KiB ring!)
        let clip: Vec<i16> = (0..12_288).map(|i| ((i % 200) as i16 - 100) * 100).collect();
        let mut cursor = hda.start_stream_async(&clip).unwrap();
        assert_eq!(cursor, 8_192); // First 16 KiB pre-filled immediately
        assert!(hda.is_stream_running());
        assert_eq!(pcm_ram.read_i16(0), clip[0]);
        assert_eq!(pcm_ram.read_i16(20), clip[10]);

        let mut tail = (clip.len() * 2).min(hda.ring_bytes());
        // Simulate hardware LPIB advancing 8 KiB -> consumes first half, refills with remaining 4096 samples!
        hda.mmio_mut().set_lpib(sd, 8_192);
        let (fed, playing) = hda.poll_stream_async(&clip[cursor..], &mut tail);
        cursor += fed;
        assert_eq!(fed, 4_096);
        assert_eq!(cursor, clip.len());
        assert!(playing);
        assert_eq!(pcm_ram.read_i16(0), clip[8_192]);

        // Advance LPIB around the ring to drain the 16 KiB tail silence -> stream stops cleanly!
        hda.mmio_mut().set_lpib(sd, 0); // +8 KiB consumed
        let (_, playing2) = hda.poll_stream_async(&clip[cursor..], &mut tail);
        assert!(playing2);
        hda.mmio_mut().set_lpib(sd, 8_192); // +8 KiB consumed -> tail reaches 0
        let (_, playing3) = hda.poll_stream_async(&clip[cursor..], &mut tail);
        assert!(!playing3);
        assert!(!hda.is_stream_running());
    }

    #[test]
    fn hda_immediate_command_fallback_without_dma() {
        let gcap = Gcap::from_raw(0x2201);
        let mmio = MockHdaMmio::new(gcap, vec![MockCodec::qemu_hda_duplex(0)]);
        let hda = HdaController::init_with_mmio(
            mmio,
            String::from("QEMU ICH9 HDA"),
            0x8086,
            0x293E,
            None,
        )
        .expect("immediate command fallback init should succeed");

        assert_eq!(hda.verb_transport(), VerbTransport::Immediate);
        assert_eq!(hda.codecs().len(), 1);
        assert_eq!(hda.codecs()[0].vendor_id, 0x1AF4);
        assert_eq!(hda.codecs()[0].device_id, 0x0022);
        assert_eq!(hda.ring_bytes(), 0);
    }

    // ========================================================================
    // 2. Legacy PC Speaker Driver Unit Tests
    // ========================================================================

    #[test]
    fn pc_speaker_pit_divisors_ports_and_non_blocking_sequence() {
        assert_eq!(pit_divisor_for_freq(440), Some(2712));
        assert_eq!(pit_divisor_for_freq(1000), Some(1193));
        assert_eq!(pit_divisor_for_freq(0), None);
        assert_eq!(pit_divisor_for_freq(10), None);
        assert_eq!(pit_divisor_for_freq(25_000), None);

        // Preserve unrelated port 0x61 upper bits (0xA4 = 1010_0100)
        let mut spkr = PcSpeaker::with_io(MockPcSpeakerIo::new(0xA4));
        spkr.play_tone(440, 50).unwrap();

        let writes = &spkr.io().writes;
        assert_eq!(writes[0], (pcspkr::PIT_CMD_PORT, pcspkr::PIT_CMD_CH2_SQUARE_WAVE));
        assert_eq!(writes[1], (pcspkr::PIT_CH2_DATA_PORT, (2712u16 & 0xFF) as u8));
        assert_eq!(writes[2], (pcspkr::PIT_CH2_DATA_PORT, (2712u16 >> 8) as u8));
        assert_eq!(writes[3], (pcspkr::SPEAKER_CTRL_PORT, 0xA7)); // bits 0..1 enabled
        assert_eq!(writes[4], (pcspkr::SPEAKER_CTRL_PORT, 0xA4)); // bits 0..1 cleared, upper preserved!
        assert_eq!(spkr.io().delayed_ms, 50);
        assert!(!spkr.is_playing());

        // Non-blocking multi-note sequence
        spkr.start_sequence(SoundEffect::WindowChime.fallback_beeps(), 1_000);
        assert!(spkr.is_playing());
        assert_eq!(spkr.active_frequency_hz(), Some(880));
        assert!(spkr.poll_sequence(1_050)); // still on note 0
        assert!(spkr.poll_sequence(1_075)); // switches to note 1 (1319 Hz)
        assert_eq!(spkr.active_frequency_hz(), Some(1319));
        assert!(!spkr.poll_sequence(1_200)); // sequence finished & silenced
        assert!(!spkr.is_playing());
        assert_eq!(spkr.io().port61, 0xA4);
    }

    // ========================================================================
    // 3. Procedural PCM Synthesizer, LUT Accuracy & Volume Scaling Tests
    // ========================================================================

    #[test]
    fn synth_sine_lut_accuracy_and_quadrant_symmetry() {
        // Verify compile-time Q15 quarter-wave LUT against exact IEEE-754 f64::sin
        for i in 0..=256usize {
            let angle = (i as f64) * core::f64::consts::FRAC_PI_2 / 256.0;
            let expected = (angle.sin() * 32_767.0).round() as i32;
            let actual = synth::SINE_LUT_QUARTER[i] as i32;
            assert!(
                (actual - expected).abs() <= 1,
                "LUT mismatch at index {i}: expected {expected}, got {actual}"
            );
        }

        // Verify key phase landmarks and anti-symmetry across all 4 quadrants
        assert_eq!(synth::sine_q15(0x0000_0000), 0);
        assert_eq!(synth::sine_q15(0x4000_0000), 32_767);
        assert_eq!(synth::sine_q15(0x8000_0000), 0);
        assert_eq!(synth::sine_q15(0xC000_0000), -32_767);

        for step in 1..64u32 {
            let phase = step << 24;
            let pos = synth::sine_q15(phase);
            let neg = synth::sine_q15(phase.wrapping_add(0x8000_0000));
            assert_eq!(pos, -neg, "half-wave anti-symmetry violated at step {step}");
        }
    }

    #[test]
    fn synth_all_effects_bounds_energy_non_clipping_and_determinism() {
        for &effect in &SoundEffect::ALL {
            let pcm = synthesize_effect(effect);
            let expected_samples =
                ((effect.duration_ms() as usize) * (SAMPLE_RATE_HZ as usize) / 1000) * 2;
            assert_eq!(pcm.len(), expected_samples, "length mismatch for {effect:?}");
            assert_eq!(pcm.len() % 2, 0);

            let peak = peak_abs_i16(&pcm);
            let rms = rms_i16(&pcm);

            // Strictly non-clipping (well below i16::MAX = 32767)
            assert!(
                peak <= MAX_SAFE_PEAK as u16,
                "{effect:?} exceeded MAX_SAFE_PEAK: peak={peak}"
            );
            assert!(
                pcm.iter().all(|&s| s != i16::MIN && s != i16::MAX),
                "{effect:?} hard-clipped at i16 extremes"
            );

            // Audible non-zero energy
            assert!(peak >= 1_500, "{effect:?} too quiet: peak={peak}");
            assert!(rms >= 400, "{effect:?} RMS energy too low: rms={rms}");

            // Click-free start and end boundaries
            assert_eq!(pcm[0], 0, "{effect:?} left channel must start at 0");
            assert_eq!(pcm[1], 0, "{effect:?} right channel must start at 0");
            assert_eq!(pcm[pcm.len() - 2], 0, "{effect:?} left channel must end at 0");
            assert_eq!(pcm[pcm.len() - 1], 0, "{effect:?} right channel must end at 0");
        }

        // Astralis Startup Chime specific stereo richness & determinism check
        let chime_a = synthesize_effect(SoundEffect::StartupChime);
        let chime_b = synthesize_effect(SoundEffect::StartupChime);
        assert_eq!(chime_a, chime_b, "synthesizer must be 100% deterministic");

        let mut left_diff_right = 0usize;
        for pair in chime_a.chunks_exact(2) {
            if pair[0] != pair[1] {
                left_diff_right += 1;
            }
        }
        assert!(
            left_diff_right > chime_a.len() / 8,
            "StartupChime should exhibit rich stereo separation"
        );

        // Mono/resampler normalization check
        let mono_24k = vec![1000i16; 240];
        let stereo_48k = hda::normalize_to_48k_stereo(&mono_24k, 24_000, 1);
        assert_eq!(stereo_48k.len(), 960); // 480 frames * 2 channels
        assert!(stereo_48k.iter().all(|&s| s == 1000));
    }

    #[test]
    fn volume_scaling_accuracy_mute_and_overflow_safety() {
        assert_eq!(scale_sample_i16(10_000, 100, false), 10_000);
        assert_eq!(scale_sample_i16(10_000, 150, false), 10_000); // clamped to 100%
        assert_eq!(scale_sample_i16(10_000, 50, false), 5_000);
        assert_eq!(scale_sample_i16(-10_000, 50, false), -5_000);
        assert_eq!(scale_sample_i16(10_000, 25, false), 2_500);
        assert_eq!(scale_sample_i16(10_000, 0, false), 0);
        assert_eq!(scale_sample_i16(10_000, 100, true), 0);
        assert_eq!(scale_sample_i16(i16::MIN, 100, false), i16::MIN);
        assert_eq!(scale_sample_i16(i16::MIN, 50, false), -16_384);
        assert_eq!(scale_sample_i16(i16::MAX, 50, false), 16_384);

        let mut buf = synthesize_tone(440, 20);
        let rms_full = rms_i16(&buf);
        scale_pcm_i16(&mut buf, 50, false);
        let rms_half = rms_i16(&buf);
        assert!(
            ((rms_half as i32) * 2 - (rms_full as i32)).abs() <= 40,
            "50% volume should halve RMS energy: full={rms_full}, half={rms_half}"
        );

        scale_pcm_i16(&mut buf, 80, true);
        assert!(buf.iter().all(|&s| s == 0), "muted buffer must be exact zero");
    }

    // ========================================================================
    // 4. AudioManager Integration Tests (Discovery Priority, Fallback & Async)
    // ========================================================================

    #[test]
    fn audio_manager_prefers_ready_hda_and_falls_back_to_pc_speaker() {
        // Case A: HDA with no codecs attached -> manager automatically selects PC Speaker fallback!
        let mut mgr_fallback = AudioManager::new_empty();
        let mmio_empty = MockHdaMmio::new(Gcap::from_raw(0x4401), vec![]);
        let hda_no_codec = HdaController::init_with_mmio(
            mmio_empty,
            String::from("Empty HDA Controller"),
            0x8086,
            0x293E,
            None,
        )
        .unwrap();
        mgr_fallback.add_managed_device(Box::new(hda_no_codec));
        mgr_fallback.add_managed_device(Box::new(PcSpeaker::with_io(MockPcSpeakerIo::new(0x00))));

        assert_eq!(mgr_fallback.device_count(), 2);
        assert!(!mgr_fallback.has_hda());
        assert_eq!(mgr_fallback.active_device_index(), Some(1)); // PC Speaker selected!

        mgr_fallback
            .trigger_effect_at(SoundEffect::StartupChime, 0)
            .unwrap();
        assert!(mgr_fallback.is_playing());
        // Poll across all 5 notes of the fallback D-major-9th arpeggio until completion
        for t in (50..=1_000).step_by(50) {
            mgr_fallback.poll_playback(t);
        }
        assert!(!mgr_fallback.is_playing());

        // Case B: Ready HDA with Realtek ALC892 + DMA ring beats PC Speaker!
        let ctrl_ram = AlignedDmaBacking::new(4096);
        let pcm_ram = AlignedDmaBacking::new(16 * 1024);
        let dma = unsafe {
            HdaDmaBuffers {
                ctrl: hda::DmaRegion::from_external(ctrl_ram.addr(), ctrl_ram.addr(), ctrl_ram.size),
                pcm_ring: hda::DmaRegion::from_external(
                    pcm_ram.addr(),
                    pcm_ram.addr(),
                    pcm_ram.size,
                ),
            }
        };
        let mmio_ok = MockHdaMmio::new(Gcap::from_raw(0x4401), vec![MockCodec::realtek_alc892(0)]);
        let hda_ok = HdaController::init_with_mmio(
            mmio_ok,
            String::from("Intel PCH HDA"),
            0x8086,
            0x1C20,
            Some(dma),
        )
        .unwrap();

        let mut mgr = AudioManager::new_empty();
        mgr.add_managed_device(Box::new(PcSpeaker::with_io(MockPcSpeakerIo::new(0x00))));
        mgr.add_managed_device(Box::new(hda_ok));
        assert!(mgr.has_hda());
        assert_eq!(mgr.active_device_index(), Some(1)); // HDA promoted over PC Speaker!
        assert!(mgr.active_device_info().unwrap().codec_name.contains("ALC892"));

        // Master volume & mute propagation
        mgr.set_volume(65).unwrap();
        assert_eq!(mgr.volume(), 65);
        assert!(mgr.devices().iter().all(|d| d.volume_percent == 65));
        assert!(mgr.toggle_mute().unwrap());
        assert!(mgr.is_muted());
        assert!(mgr.devices().iter().all(|d| d.muted));
        assert!(!mgr.toggle_mute().unwrap());

        // Non-blocking startup chime queues remaining PCM samples without blocking!
        mgr.trigger_effect_at(SoundEffect::StartupChime, 100).unwrap();
        assert!(mgr.is_playing());
        assert!(mgr.pending_samples() > 100_000);
        mgr.stop_playback();
        assert!(!mgr.is_playing());
        assert_eq!(mgr.pending_samples(), 0);
    }

    #[test]
    fn hda_mixer_unity_gain_and_software_volume_fallback() {
        // 1. Verify Realtek ALC892 intermediate mixer receives 0 dB unity step (31, unmuted).
        let ctrl_ram = AlignedDmaBacking::new(4096);
        let pcm_ram = AlignedDmaBacking::new(8192);
        let dma = unsafe {
            HdaDmaBuffers {
                ctrl: hda::DmaRegion::from_external(ctrl_ram.addr(), ctrl_ram.addr(), ctrl_ram.size),
                pcm_ring: hda::DmaRegion::from_external(
                    pcm_ram.addr(),
                    pcm_ram.addr(),
                    pcm_ram.size,
                ),
            }
        };
        let mmio = MockHdaMmio::new(Gcap::from_raw(0x4401), vec![MockCodec::realtek_alc892(0)]);
        let hda = HdaController::init_with_mmio(
            mmio,
            String::from("Intel HDA"),
            0x8086,
            0x1C20,
            Some(dma),
        )
        .unwrap();
        let alc = &hda.mmio().codecs[0];
        assert_eq!(alc.last_mixer_out_amp & 0xFF, 31, "mixer output amp must be unmuted at 0 dB");
        assert_eq!(alc.last_mixer_in_amp & 0xFF, 31, "mixer input amp must be unmuted at 0 dB");

        // 2. Verify fixed-gain codec (0 hardware amp steps) applies software scaling in DMA buffer!
        let ctrl_ram2 = AlignedDmaBacking::new(4096);
        let pcm_ram2 = AlignedDmaBacking::new(8192);
        let dma2 = unsafe {
            HdaDmaBuffers {
                ctrl: hda::DmaRegion::from_external(
                    ctrl_ram2.addr(),
                    ctrl_ram2.addr(),
                    ctrl_ram2.size,
                ),
                pcm_ring: hda::DmaRegion::from_external(
                    pcm_ram2.addr(),
                    pcm_ram2.addr(),
                    pcm_ram2.size,
                ),
            }
        };
        let mmio2 = MockHdaMmio::new(Gcap::from_raw(0x2201), vec![MockCodec::fixed_gain_codec(0)]);
        let mut hda_sw = HdaController::init_with_mmio(
            mmio2,
            String::from("Intel HDMI HDA"),
            0x8086,
            0x280B,
            Some(dma2),
        )
        .unwrap();
        hda_sw.set_volume(50).unwrap();
        let input = vec![10_000i16; 64];
        hda_sw.start_stream_async(&input).unwrap();
        assert_eq!(pcm_ram2.read_i16(0), 5_000);

        hda_sw.set_muted(true).unwrap();
        hda_sw.start_stream_async(&input).unwrap();
        assert_eq!(pcm_ram2.read_i16(0), 0);
    }

    #[test]
    fn synth_adsr_envelope_and_pc_speaker_pitch_estimation() {
        let env = AdsrEnvelope {
            attack_ms: 10,
            decay_ms: 20,
            sustain_q15: 16_384,
            hold_ms: 30,
            release_ms: 40,
        };
        assert_eq!(env.total_ms(), 100);
        // Attack starts at 0 and climbs monotonically to near Q15_ONE at 10 ms (480 frames).
        assert_eq!(env.gain_q15(0, SAMPLE_RATE_HZ), 0);
        let mid_attack = env.gain_q15(240, SAMPLE_RATE_HZ);
        let end_attack = env.gain_q15(479, SAMPLE_RATE_HZ);
        assert!(mid_attack > 10_000 && end_attack > 32_000);
        // Sustain hold at 45 ms (2160 frames) equals exact sustain_q15.
        assert_eq!(env.gain_q15(2_160, SAMPLE_RATE_HZ), 16_384);
        // Release tapers below sustain and hits exact 0 at/after 100 ms (4800 frames).
        let mid_release = env.gain_q15(3_840, SAMPLE_RATE_HZ);
        assert!(mid_release > 0 && mid_release < 16_384);
        assert_eq!(env.gain_q15(4_800, SAMPLE_RATE_HZ), 0);

        // Verify PC speaker zero-crossing pitch estimator recovers 440 Hz accurately!
        let tone_440 = synthesize_tone(440, 50);
        let est = pcspkr::estimate_dominant_freq_hz(&tone_440, SAMPLE_RATE_HZ, CHANNELS).unwrap();
        assert!(
            (est as i32 - 440).abs() <= 20,
            "expected ~440 Hz estimate, got {est} Hz"
        );
    }
}
