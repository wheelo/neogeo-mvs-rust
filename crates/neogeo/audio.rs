//! Sound: the YM2610's sample playback and square waves, mixed to 48 kHz stereo.
//!
//! The MVS sound system is a Z80 driving a YM2610. What this module implements today:
//!
//! * **ADPCM-A** — six channels of 4-bit DPCM out of the cartridge's 16 MiB sample ROM. The
//!   encoding is a fixed step table with one sign bit, which is why percussion and bass lines
//!   survive a plain implementation; the reference table is [`ADPCM_A_STEP`].
//! * **SSG** — three square-wave channels with 4-bit volume and a shared tone divider, which is
//!   what the arcade uses for many of the sound effects and for melody in older titles.
//! * a mixer that sums both, applies the master volume and writes 16-bit stereo.
//!
//! Not implemented yet (and named here so nobody has to guess): the **FM** operators, **ADPCM-B**
//! (the adaptive delta channel), the LFO and the SSG envelope generator. `README.md` tracks them
//! as the remaining work on the audio side.

use crate::util::Wav;

/// The YM2610's ADPCM-A step table: sixteen fixed magnitudes, selected by the low three bits of
/// the code; the top bit of the code is the sign.
pub const ADPCM_A_STEP: [i32; 8] = [16, 17, 19, 21, 23, 25, 28, 31];

pub const ADPCM_A_CHANNELS: usize = 6;
pub const SSG_CHANNELS: usize = 3;
pub const SAMPLE_RATE: u32 = 48_000;

/// One ADPCM-A channel: where it is playing in the sample ROM and its accumulated signal.
#[derive(Clone, Copy, Default)]
struct AdpcmAChannel {
    start: usize,
    end: usize,
    cursor: usize,
    signal: i32,
    playing: bool,
    volume: u8,
}

/// One SSG square-wave channel.
#[derive(Clone, Copy, Default)]
struct SsgChannel {
    divider: u16,
    counter: u32,
    level: bool,
    volume: u8,
    enabled: bool,
}

pub struct Ym2610 {
    adpcm: [AdpcmAChannel; ADPCM_A_CHANNELS],
    ssg: [SsgChannel; SSG_CHANNELS],
    /// 0..=1, set from the host's volume slider.
    pub master_volume: f32,
}

impl Default for Ym2610 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2610 {
    pub fn new() -> Self {
        Self {
            adpcm: [AdpcmAChannel::default(); ADPCM_A_CHANNELS],
            ssg: [SsgChannel::default(); SSG_CHANNELS],
            master_volume: 0.7,
        }
    }

    /// Start an ADPCM-A channel on `len` bytes of the sample ROM from `start`.
    pub fn play_adpcm_a(&mut self, channel: usize, start: usize, len: usize, volume: u8) {
        if channel >= ADPCM_A_CHANNELS {
            return;
        }
        let ch = &mut self.adpcm[channel];
        ch.start = start;
        // ADPCM-A samples are addressed in 256-byte blocks; keep the range block aligned.
        ch.end = start + (len & !0xFF);
        ch.cursor = start;
        ch.signal = 0;
        ch.playing = len > 0;
        ch.volume = volume;
    }

    pub fn stop_adpcm_a(&mut self, channel: usize) {
        if let Some(ch) = self.adpcm.get_mut(channel) {
            ch.playing = false;
        }
    }

    pub fn set_ssg(&mut self, channel: usize, divider: u16, volume: u8, enabled: bool) {
        if let Some(ch) = self.ssg.get_mut(channel) {
            ch.divider = divider.max(1);
            ch.volume = volume & 0x0F;
            ch.enabled = enabled;
        }
    }

    /// Is anything sounding? Lets a host skip mixing entirely on a silent frame.
    pub fn active(&self) -> bool {
        self.adpcm.iter().any(|c| c.playing) || self.ssg.iter().any(|c| c.enabled && c.volume > 0)
    }

    /// Advance one output sample and return it, mixed and already scaled to 16-bit.
    pub fn next_sample(&mut self, sample_rom: &[u8]) -> i16 {
        let mut mixed = 0i32;
        for ch in self.adpcm.iter_mut() {
            if !ch.playing {
                continue;
            }
            if ch.cursor >= ch.end || ch.cursor + 1 >= sample_rom.len() {
                ch.playing = false;
                continue;
            }
            // Two 4-bit codes per byte, high nibble first.
            let byte = sample_rom[ch.cursor] as i32;
            for nibble in [byte >> 4, byte & 0x0F] {
                // A block header occupies the first byte of every 256-byte page; the low bit is
                // the end-of-sample marker, which the loop above already honours by range.
                let step = ADPCM_A_STEP[(nibble & 7) as usize];
                ch.signal = (ch.signal + if nibble & 8 != 0 { -step } else { step }).clamp(-2048, 2047);
                mixed += ch.signal * ch.volume as i32 / 16;
            }
            ch.cursor += 1;
        }
        for ch in self.ssg.iter_mut() {
            if !ch.enabled || ch.volume == 0 {
                continue;
            }
            ch.counter = ch.counter.wrapping_add(1);
            // The SSG's tone counter toggles the level every `divider` input clocks; at 48 kHz
            // the input clock is scaled to keep the arcade's pitch range.
            if ch.counter >= (ch.divider as u32 * 4).max(1) {
                ch.counter = 0;
                ch.level = !ch.level;
            }
            let amplitude = (ch.volume as i32 * 2048) / 16;
            mixed += if ch.level { amplitude } else { -amplitude };
        }
        let scaled = (mixed as f32 * self.master_volume / 4.0).clamp(-32768.0, 32767.0);
        scaled as i16
    }

    /// Render `frames` stereo samples into an interleaved buffer.
    pub fn render(&mut self, sample_rom: &[u8], frames: usize, out: &mut Vec<i16>) {
        out.reserve(frames * 2);
        for _ in 0..frames {
            let s = self.next_sample(sample_rom);
            out.push(s);
            out.push(s);
        }
    }

    /// Render to a WAV file's bytes (a convenient way to audition a sound test).
    pub fn render_wav(&mut self, sample_rom: &[u8], frames: usize) -> Vec<u8> {
        let mut pcm = Vec::with_capacity(frames * 2);
        self.render(sample_rom, frames, &mut pcm);
        Wav::encode(SAMPLE_RATE, 2, &pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_a_decodes_a_dc_run_to_a_rising_signal() {
        // All nibbles 0 -> +16 per sample, so the channel walks upward and clamps at 2047.
        let mut rom = vec![0x00u8; 512];
        let mut chip = Ym2610::new();
        chip.master_volume = 1.0;
        chip.play_adpcm_a(0, 0, 512, 16);
        let mut out = Vec::new();
        chip.render(&rom, 600, &mut out);
        assert!(out.iter().any(|&s| s > 0), "the DPCM signal should rise");
        // It stops at the end of the sample.
        assert!(!chip.adpcm[0].playing);
        rom[0] = 0xFF;
        assert!(chip.adpcm[0].signal <= 2047);
    }

    #[test]
    fn ssg_square_toggles() {
        let rom = vec![0u8; 16];
        let mut chip = Ym2610::new();
        chip.set_ssg(0, 4, 15, true);
        let mut out = Vec::new();
        chip.render(&rom, 64, &mut out);
        let has_positive = out.iter().any(|&s| s > 0);
        let has_negative = out.iter().any(|&s| s < 0);
        assert!(has_positive && has_negative, "a square wave must cross zero");
    }

    #[test]
    fn silent_chip_reports_inactive() {
        let chip = Ym2610::new();
        assert!(!chip.active());
    }

    #[test]
    fn wav_export_has_the_right_length() {
        let rom = vec![0x11u8; 256];
        let mut chip = Ym2610::new();
        chip.play_adpcm_a(1, 0, 256, 8);
        let wav = chip.render_wav(&rom, 100);
        assert_eq!(wav.len(), 44 + 100 * 2 * 2);
    }
}
