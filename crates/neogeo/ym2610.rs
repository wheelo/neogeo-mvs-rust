//! The YM2610 (OPNB): SSG, FM, ADPCM-A and ADPCM-B, driven by the Z80's register writes.
//!
//! The sound board is a Z80 with this chip. Until now the project only had a *timer/status* stub
//! (enough for the drivers to boot) plus a separate toy renderer for the CLI's audio self-test, so
//! the game itself produced no sound. This module is the real chip: it decodes the YM2610's register
//! map and synthesises the four sound sources.
//!
//! ## Rates, from the hardware
//!
//! * **FM** (and the output rate) = `clock / 144` ≈ 55,555 Hz.
//! * **ADPCM-A** is clocked every fourth FM sample (`env_counter & 3 == 0`), ≈ 13,888 Hz; its pitch
//!   is fixed by the hardware.
//! * **ADPCM-B** is clocked on every FM sample; its `delta-N` register sets the pitch.
//! * **SSG** runs off `clock / 2`; [`Ssg`] counts that clock directly.
//!
//! ## What is faithful and what is not
//!
//! * **ADPCM-A / ADPCM-B** follow the MSM5205-style decoder exactly as MAME's `ymfm` implements it:
//!   the 49-entry step table, the `{-1,-1,-1,-1,2,5,7,9}` step updates, the 12-bit (A) / 16-bit (B)
//!   accumulators and the high-nibble-first byte order.
//! * **FM** is *functional*, not bit-exact: four operators, the eight algorithms, feedback, detune /
//!   multiple, total level and a rate-based ADSR. It is a real OPN-style synth (direct sine, dB
//!   envelope) but it will not match `ymfm` sample for sample; `audio-compare` measures the gap
//!   rather than pretending otherwise.
//! * **SSG** has the three tone channels and the noise generator with 4-bit volume; the hardware's
//!   envelope generator is not modelled.

/// YM2610 master clock on the MVS.
pub const CLOCK: u32 = 8_000_000;
/// FM sample rate: `clock / 144`.
pub const FM_RATE: u32 = CLOCK / 144;

/// The MSM5205 step table (MAME `ymfm_adpcm.cpp`).
const ADPCM_STEPS: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552,
];

const STEP_INC: [i32; 8] = [-1, -1, -1, -1, 2, 5, 7, 9];

/// SSG volume 0..=31 to amplitude, from `ymfm_ssg.cpp` (`s_amplitudes`, biased so 0 == 0).
/// The register's 4-bit volume is doubled and forced odd (`volume * 2 | 1`), so index 31 is the
/// loudest a single channel can be.
const SSG_AMPLITUDES: [i16; 32] = [
    0, 32, 78, 141, 178, 222, 262, 306, 369, 441, 509, 585, 701, 836, 965, 1112, 1334, 1595, 1853,
    2146, 2576, 3081, 3576, 4135, 5000, 6006, 7023, 8155, 9963, 11976, 14132, 16382,
];

/// The YM2610's ADPCM-A and ADPCM-B address/limit registers count **256-byte units**: ymfm builds
/// both engines with `address_shift = 8` (`ym2610::ym2610`: `m_adpcm_a(intf, 8), m_adpcm_b(intf, 8)`),
/// so a 16-bit register times 256 spans the 16 MiB sample ROM exactly. Shifting by 1 (the old code)
/// could only reach the first 128 KiB, so every segment played from the wrong place and stopped
/// early — which is why KOF '98's ADPCM-B stream went quiet after one burst.
const ADPCM_ADDRESS_SHIFT: usize = 8;

/// One ADPCM-A channel (six of them).
#[derive(Clone, Copy, Default)]
struct AdpcmA {
    playing: bool,
    address: usize,
    nibble: bool,
    byte: u8,
    signal: i32,
    step: usize,
}

/// ADPCM-B: one channel with its own pitch, limits and looping.
///
/// A faithful port of ymfm `adpcm_b_channel`, which is a *resampling* decoder rather than one
/// nibble per sample: `position` accumulates `delta_n` (16.16), a nibble is consumed when it
/// overflows, and the output is a linear interpolation between the previous and current 16-bit
/// accumulator. Like ymfm's channel (which holds a `adpcm_b_registers &`), it owns its registers.
#[derive(Default)]
struct AdpcmB {
    regs: [u8; 0x11],
    /// Externally visible status bits (`$1C` reads these): EOS, BRDY, PLAYING — plus the three
    /// internal ones ymfm keeps in the same word.
    status: u32,
    /// Bytes read from the sample ROM, left-justified; `nibbles` is how many 4-bit groups remain.
    buffer: u32,
    nibbles: u32,
    /// Fractional position inside the current nibble, 16.16 (only the low 16 bits are kept).
    position: u32,
    /// Current byte address. `None` is ymfm's `LATCH_ADDRESS`: the start register is picked up on
    /// the first access, because a driver may program it *after* the control byte.
    address: Option<u32>,
    accumulator: i32,
    output: i32,
    prev_output: i32,
    step: i32,
}

impl AdpcmB {
    const STATUS_EOS: u32 = 0x01;
    const STATUS_BRDY: u32 = 0x02;
    const STATUS_PLAYING: u32 = 0x04;
    const INTERNAL_DRAIN: u32 = 0x08;
    const INTERNAL_PLAYING: u32 = 0x10;
    const INTERNAL_SUPPRESS_WRITE: u32 = 0x20;

    const STEP_MIN: i32 = 127;
    const STEP_MAX: i32 = 24576;

    /// ymfm `adpcm_b_registers::reset` + `adpcm_b_channel::reset`: registers cleared except for a
    /// wide-open limit, and the channel idle with a ready flag.
    fn new() -> Self {
        let mut b = Self::default();
        for r in &mut b.regs[0x0C..=0x0D] {
            *r = 0xFF;
        }
        b.reset_channel();
        b
    }

    fn reset_channel(&mut self) {
        self.status = Self::STATUS_BRDY;
        self.buffer = 0;
        self.nibbles = 0;
        self.position = 0;
        self.address = Some(0);
        self.accumulator = 0;
        self.output = 0;
        self.prev_output = 0;
        self.step = Self::STEP_MIN;
    }

    fn set_status(&mut self, set: u32, reset: u32) {
        self.status = (self.status & !reset) | set;
    }

    fn playing(&self) -> bool {
        self.status & Self::INTERNAL_PLAYING != 0
    }

    // The register getters of ymfm `adpcm_b_registers`. Only the ones this channel reads are here.
    fn start(&self) -> u32 {
        self.regs[0x02] as u32 | (self.regs[0x03] as u32) << 8
    }
    fn end(&self) -> u32 {
        self.regs[0x04] as u32 | (self.regs[0x05] as u32) << 8
    }
    fn limit(&self) -> u32 {
        self.regs[0x0C] as u32 | (self.regs[0x0D] as u32) << 8
    }
    fn delta_n(&self) -> u32 {
        self.regs[0x09] as u32 | (self.regs[0x0A] as u32) << 8
    }

    /// ymfm `advance_address`: step one byte, reporting `true` when the end address is reached.
    fn advance_address(&mut self) -> bool {
        // The YM2610 always uses a shift of 8 (256-byte units).
        const SHIFT: u32 = 8;
        let Some(addr) = self.address else {
            return false;
        };
        let mask = (1 << SHIFT) - 1;
        if addr & mask == mask {
            let unit = addr >> SHIFT;
            if unit == self.end() {
                return true;
            } else if unit == self.limit() {
                self.address = Some(0);
                return false;
            }
        }
        self.address = Some((addr + 1) & 0xFF_FFFF);
        false
    }

    /// ymfm `request_data` on the YM2610's external-ROM path: append the byte at the current
    /// address and advance, reporting `true` when that byte was the last one of the segment.
    fn request_data(&mut self, rom: &[u8]) -> bool {
        if self.address.is_none() {
            self.address = Some(self.start() << 8);
        }
        let addr = self.address.unwrap_or(0) as usize;
        let data = rom.get(addr).copied().unwrap_or(0);
        self.append_buffer_byte(data);
        // ymfm mirrors the byte into the `cpudata` register (`m_regs.write(0x08, data)`), which is
        // what the dummy-read path below pads its buffer with.
        self.regs[0x08] = data;
        self.advance_address()
    }

    /// ymfm `append_buffer_byte`: push eight more bits onto the left-justified nibble buffer.
    fn append_buffer_byte(&mut self, data: u8) {
        self.buffer |= (data as u32) << (24 - 4 * self.nibbles);
        self.nibbles += 2;
    }

    /// ymfm `adpcm_b_channel::read_ram`: the "dummy read" a write to `$18` triggers in external,
    /// non-record mode. It consumes two nibbles and refills from the sample ROM, tracking the
    /// `DRAIN` flag for the tail of a segment. Returns the consumed byte for completeness (the
    /// YM2610 does not expose it).
    fn read_ram(&mut self, rom: &[u8]) -> u32 {
        if self.address.is_none() {
            self.set_status(0, Self::INTERNAL_DRAIN);
            while self.nibbles < 4 {
                let cpudata = self.regs[0x08];
                self.append_buffer_byte(cpudata);
            }
        }
        let result = self.consume_nibbles(2);
        self.set_status(Self::STATUS_BRDY, 0);
        if self.status & Self::INTERNAL_DRAIN != 0 {
            if self.nibbles == 0 {
                self.set_status(Self::STATUS_EOS, Self::INTERNAL_DRAIN);
                if self.regs[0x00] & 0x10 != 0 {
                    let cpudata = self.regs[0x08];
                    self.append_buffer_byte(cpudata);
                    self.address = Some(self.start() << 8);
                    self.request_data(rom);
                } else {
                    self.address = None;
                }
            }
        } else if self.request_data(rom) {
            self.set_status(Self::INTERNAL_DRAIN, 0);
        }
        result
    }

    /// ymfm `consume_nibbles`: take `count` nibbles off the front of the buffer.
    fn consume_nibbles(&mut self, count: u32) -> u32 {
        let result = self.buffer >> (32 - 4 * count);
        self.buffer <<= 4 * count;
        self.nibbles = self.nibbles.saturating_sub(count);
        result
    }

    /// ymfm `adpcm_b_channel::write`: only the control register (`$10`) does anything here.
    ///
    /// ymfm also gives `$18` (the data register) a side effect — an external, non-record write runs a
    /// `read_ram()` cycle that consumes two nibbles and advances the address — which is how a driver
    /// can prime the decoder. That path is not modelled: KOF '98 never writes `$18` (its bank-0 `$08`
    /// writes are the SSG volumes), and an unexercised port is worse than an honest gap.
    /// ymfm `adpcm_b_channel::write`. The control register (`$10`) is handled below; `$18` (the data
    /// register) has a side effect in external, non-record mode — a `read_ram()` cycle that consumes
    /// two nibbles and advances the address, which is how a driver primes the decoder. The YM2610
    /// forces external on and recording off, so that is the only reachable branch here.
    fn write(&mut self, reg: usize, value: u8, rom: &[u8]) {
        self.regs[reg & 0x0F] = value;
        if reg & 0x0F == 0x08 {
            if self.regs[0x00] & 0x80 == 0 {
                self.read_ram(rom);
            }
            return;
        }
        if reg & 0x0F == 0x00 {
            if self.regs[0x00] & 0x01 != 0 {
                // Reset flag: stops playback and holds the output, but keeps PLAYING visible.
                let eos = if self.playing() { Self::STATUS_EOS } else { 0 };
                self.set_status(Self::STATUS_BRDY | eos, Self::INTERNAL_PLAYING);
            } else {
                // All other modes set up for an operation.
                self.set_status(
                    Self::STATUS_BRDY,
                    Self::STATUS_PLAYING
                        | Self::INTERNAL_DRAIN
                        | Self::INTERNAL_PLAYING
                        | Self::INTERNAL_SUPPRESS_WRITE,
                );
                // Latch the address at the next access: the driver may program start/end after
                // this command byte.
                self.address = None;
                if self.regs[0x00] & 0x80 != 0 {
                    self.buffer = 0;
                    self.nibbles = 0;
                    self.position = 0;
                    self.accumulator = 0;
                    self.step = Self::STEP_MIN;
                    self.output = 0;
                    self.set_status(
                        Self::STATUS_PLAYING | Self::INTERNAL_PLAYING,
                        Self::STATUS_EOS,
                    );
                }
            }
        }
    }

    /// ymfm `adpcm_b_channel::clock`. `rom` is the sample ROM; called once per FM sample.
    fn clock(&mut self, rom: &[u8]) {
        // Only process if active (recording is not supported and is forced off on this chip).
        if self.regs[0x00] & 0x80 == 0 || !self.playing() {
            self.prev_output = self.output;
            self.position = 0;
            self.set_status(0, Self::INTERNAL_PLAYING);
            return;
        }

        // Advance the fractional position by the pitch step; one nibble per overflow.
        let position = self.position.wrapping_add(self.delta_n());
        self.position = position & 0xFFFF;
        if position < 0x10000 {
            return;
        }

        if self.nibbles != 0 {
            let data = self.consume_nibbles(1);
            let lo = (data & 7) as i32;
            let mut delta = (2 * lo + 1) * self.step / 8;
            if data & 8 != 0 {
                delta = -delta;
            }
            self.accumulator = (self.accumulator + delta).clamp(-32768, 32767);
            // ymfm `s_step_scale`: 0.9, 0.9, 0.9, 0.9, 1.2, 1.6, 2.0, 2.4 (scaled by 64).
            const STEP_SCALE: [i32; 8] = [57, 57, 57, 57, 77, 102, 128, 153];
            self.step =
                (self.step * STEP_SCALE[lo as usize] / 64).clamp(Self::STEP_MIN, Self::STEP_MAX);
            self.prev_output = self.output;
            self.output = self.accumulator;

            if self.nibbles == 0 {
                // Drained: end of sample, or a repeat point.
                self.accumulator = 0;
                self.step = Self::STEP_MIN;
                self.set_status(Self::STATUS_EOS, 0);
                if self.regs[0x00] & 0x10 == 0 {
                    self.set_status(0, Self::INTERNAL_PLAYING);
                }
            }
        }

        // Keep at least three nibbles buffered, and handle the end of the segment.
        if self.playing() && self.nibbles < 3 && self.request_data(rom) {
            // The final three samples are not played.
            self.consume_nibbles(3);
            debug_assert_eq!(self.nibbles, 1);
            if self.regs[0x00] & 0x10 != 0 {
                self.address = Some(self.start() << 8);
            }
        }
    }

    /// ymfm `adpcm_b_channel::output` with `rshift = 1` (OPNB): interpolate, then apply the level.
    fn sample(&self) -> i32 {
        let pos = self.position as i32;
        let result =
            (self.prev_output * ((self.position as i32 ^ 0xFFFF) + 1) + self.output * pos) >> 16;
        (result as i64 * self.regs[0x0B] as i64 >> 9) as i32
    }
}

/// One SSG tone channel.
/// One FM operator.
#[derive(Clone, Copy)]
struct Op {
    /// Phase accumulator, 32-bit: the top 10 bits index the sine.
    phase: u32,
    /// Key-on state, so the envelope knows whether to attack or release.
    keyed: bool,
    /// ymfm `m_env_state`: 0 attack, 1 decay, 2 sustain, 3 release.
    state: u8,
    /// ymfm `m_env_attenuation`, 0..=0x3ff (0 = loudest, 0x3ff = silent). This is an
    /// **attenuation**, not a level: the linear amplitude comes from `attenuation_to_volume`.
    env: u32,
    /// Cached 6-bit EG rates for attack/decay/sustain/release (ymfm `m_cache.eg_rate`).
    eg_rate: [u32; 4],
    /// Cached sustain attenuation (ymfm `m_cache.eg_sustain`).
    eg_sustain: u32,
    /// Cached ymfm `opdata_cache` values (recomputed by `cache_operator` on key-on / register change).
    phase_step: u32,
    total_level: u32,
    cached_detune: i32,
    cached_multiple: u32,
    /// ymfm caches `PHASE_STEP_DYNAMIC` when the channel has a non-zero PM sensitivity, and then
    /// recomputes the step on every sample from the LFO's raw PM value.
    pm_dynamic: bool,
}

impl Default for Op {
    fn default() -> Self {
        Self {
            phase: 0,
            keyed: false,
            state: 3,
            env: 0x3ff,
            eg_rate: [0; 4],
            eg_sustain: 0,
            phase_step: 0,
            total_level: 0,
            cached_detune: 0,
            cached_multiple: 1,
            pm_dynamic: false,
        }
    }
}

/// One FM channel: four operators plus its algorithm/feedback.
#[derive(Clone, Copy, Default)]
struct FmChannel {
    ops: [Op; 4],
    feedback: u8,
    algorithm: u8,
    /// Detune/multiple per operator, taken from registers `$30..`.
    multiple: [u8; 4],
    detune: [i8; 4],
    /// Total level, 0..=127 (0 = loudest).
    tl: [u8; 4],
    /// Attack/decay/sustain/release rates per operator (0..=31).
    ar: [u8; 4],
    dr: [u8; 4],
    sr: [u8; 4],
    rr: [u8; 4],
    /// Sustain level (0..=15).
    sl: [u8; 4],
    /// Key-scale rate per operator (`$50` bits 6-7).
    ksr: [u8; 4],
    /// Frequency: block and F-number from `$A0`/`$A4`.
    block: u8,
    fnum: u16,
    /// Left/right enable from `$B4+ch`.
    pan: u8,
    /// LFO sensitivities from `$B4+ch`: AM bits 4-5, PM bits 0-2.
    am_sens: u8,
    pm_sens: u8,
    /// Per-operator LFO AM enable (`$60+op*4+ch` bit 7).
    am_enable: [bool; 4],
    /// Key state, so `$28` edges only fire once per transition (the register is written often).
    keyed: bool,
    /// ymfm `m_feedback[2]` / `m_feedback_in`: operator-1 self-feedback history across samples.
    fb_hist: [i32; 2],
    fb_in: i32,
}

/// How often the driver touched each part of the chip. "No sound" is answered by these numbers:
/// either the Z80 never writes the chip, or it writes it and our decode drops the writes.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub ssg: u64,
    pub fm: u64,
    pub adpcm_a: u64,
    pub adpcm_b: u64,
    pub adpcm_a_keyons: u64,
    pub adpcm_b_keyons: u64,
    pub fm_keyons: u64,
    /// Peak of each source as it reaches the mixer "no sound" then says *which* of the four
    /// generators is silent instead of only `peak 0` for the whole mix.
    pub peak_ssg: i32,
    pub peak_fm: i32,
    pub peak_adpcm_a: i32,
    pub peak_adpcm_b: i32,
    /// Samples where each source was non-zero.
    pub live_ssg: u64,
    pub live_fm: u64,
    pub live_adpcm_a: u64,
    pub live_adpcm_b: u64,
    /// Histogram of the values written to `$28` (FM key on/off), both banks. The driver's encoding
    /// is the only way to tell a key-on from a key-off here: this is the field that settles it.
    pub keyon_vals: [u64; 256],
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            ssg: 0,
            fm: 0,
            adpcm_a: 0,
            adpcm_b: 0,
            adpcm_a_keyons: 0,
            adpcm_b_keyons: 0,
            fm_keyons: 0,
            peak_ssg: 0,
            peak_fm: 0,
            peak_adpcm_a: 0,
            peak_adpcm_b: 0,
            live_ssg: 0,
            live_fm: 0,
            live_adpcm_a: 0,
            live_adpcm_b: 0,
            keyon_vals: [0; 256],
        }
    }
}

/// Which generator reaches the output. `All` is the real mix; the others exist so a WAV can be
/// measured one source at a time (`KOF98_AUDIO_SOLO`, see `docs/AUDIO-RADAR.md`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Solo {
    All,
    Ssg,
    Fm,
    AdpcmA,
    AdpcmB,
}

pub struct Ym2610 {
    pub stats: Stats,
    /// ymfm's `m_env_counter`: envelopes clock at 1/3 of the sample rate on the OPN.
    env_counter: u32,
    /// `KOF98_AUDIO_SOLO`: keep one generator in the mix, for diagnosis only.
    solo: Solo,
    /// `KOF98_ADPCM_B_PAN=<hex>`: diagnostic override for the ADPCM-B pan register.
    b_pan_override: u8,
    /// Writes per (bank, register): `[bank][reg]`. Diagnostics only — it names the register a
    /// stuck driver is hammering.
    pub reg_writes: [[u64; 256]; 2],
    /// Register address latches: [lower bank, upper bank].
    addr: [u8; 2],
    regs: [[u8; 0x100]; 2],
    ticks: u64,
    adpcm_a: [AdpcmA; 6],
    adpcm_b: AdpcmB,
    /// ADPCM-B registers live in `AdpcmB::regs` (ymfm keeps them in the channel).
    ssg_tone_count: [u32; 3],
    ssg_tone_state: [u32; 3],
    ssg_noise_count: u32,
    ssg_noise_state: u32,
    ssg_envelope_count: u32,
    ssg_envelope_state: u32,
    ssg_sampindex: u32,
    ssg_last: [i32; 3],
    fm: [FmChannel; 6],
    /// OPN LFO state (ymfm `m_lfo_counter` / `m_lfo_am`): a 7-bit AM value at bits 8-14 and a signed
    /// 5-bit PM value at bits 10-14, advanced by `clock_noise_and_lfo` once per FM sample.
    lfo_counter: u32,
    lfo_am: u32,
    /// State of the 55,555 Hz -> 48 kHz conversion, carried across `render` calls: fractional
    /// position, the chip sample to interpolate from, and the lookahead queue.
    rs_frac: f64,
    rs_prev: [i32; 2],
    rs_started: bool,
    rs_queue: std::collections::VecDeque<[i16; 2]>,
    /// OPN write-pair latch for the `$A0-$AF` frequency registers (ymfm
    /// `opn_registers_base::write`): slot 0 is the `$A0-$A7` group, slot 1 the `$A8-$AF` group,
    /// shared by both address banks. An upper-half write only lands here.
    fm_latch: [u8; 2],
    /// Timer state, in Z80 clocks (the MVS Z80 is 4 MHz; the YM2610 clock is 8 MHz).
    ///
    /// OPNA `$27` is a control word: bit0/1 = load timer A/B, bit2/3 = enable its IRQ, bit4/5 =
    /// reset its flag, bit6 = load both, bit7 = reset both. The *flag* is what the status register
    /// reports, and the IRQ line follows (flag && enabled).
    timer_a_due: Option<u64>,
    timer_b_due: Option<u64>,
    pub timer_a_period: u64,
    pub timer_b_period: u64,
    /// ADPCM status port (`& 3 == 2`): bit 7 = live EOS, bit 6 a copy of it (ymfm keeps both).
    eos_status: u8,
    /// Which EOS bits the status port exposes; `$1C` writes mask them (`~data & 0xBF`) and clear them.
    flag_mask: u8,
    /// Timer A's raw programming ($24 high 8 bits, $25 low 2): OPN-B keeps the period here, not in
    /// $30/$31 (those are FM DT/MULT).
    timer_a_hi: u8,
    timer_a_lo: u8,
    timer_a_enabled: bool,
    timer_b_enabled: bool,
    timer_a_flag: bool,
    timer_b_flag: bool,
    /// Last clock value seen, so a register write can arm a timer relative to "now".
    now: u64,
    /// Status bit 7 is *busy*, and ymfm keeps it set for `32 * prescale` chip clocks after a write
    /// (`ymfm_set_busy_end`). The old code reported the IRQ line there instead, so the driver always
    /// read `$81` where MAME reads `$00`/`$01`, and took a different branch.
    busy_until: u64,
    /// Set on any FM register write; the cache is rebuilt at the start of the next render (ymfm's
    /// `m_modified_channels`).
    fm_modified: bool,
}

impl Default for Ym2610 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2610 {
    pub fn new() -> Self {
        let solo = match std::env::var("KOF98_AUDIO_SOLO")
            .unwrap_or_default()
            .as_str()
        {
            "ssg" => Solo::Ssg,
            "fm" => Solo::Fm,
            "a" | "adpcm_a" => Solo::AdpcmA,
            "b" | "adpcm_b" => Solo::AdpcmB,
            _ => Solo::All,
        };
        // ymfm's `adpcm_a_registers::reset`: the per-channel level/pan registers come up as `$DF`
        // (instrument level 31 = loudest, both pans on, i.e. centred). Some Neo Geo homebrew relies
        // on it, and KOF '98 never writes these six registers at all: MAME logs only `$101 = $3F`
        // (the ADPCM-A total level) for a whole run, so everything else stays at these defaults.
        // Starting from 0 muted every channel (pan 0) and set the level to the quietest step.
        let mut regs = [[0u8; 0x100]; 2];
        for ch in 0..6 {
            regs[1][0x08 + ch] = 0xDF;
        }
        Self {
            stats: Stats::default(),
            solo,
            env_counter: 0,
            fm_modified: false,
            b_pan_override: std::env::var("KOF98_ADPCM_B_PAN")
                .ok()
                .and_then(|s| u8::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
                .unwrap_or(0),
            reg_writes: [[0; 256]; 2],
            addr: [0; 2],
            regs,
            ticks: 0,
            adpcm_a: [AdpcmA::default(); 6],
            adpcm_b: AdpcmB::new(),
            ssg_tone_count: [0; 3],
            ssg_tone_state: [0; 3],
            ssg_noise_count: 0,
            ssg_noise_state: 1,
            ssg_envelope_count: 0,
            ssg_envelope_state: 0,
            ssg_sampindex: 0,
            ssg_last: [0; 3],
            fm: [FmChannel::default(); 6],
            lfo_counter: 0,
            lfo_am: 0x3f,
            rs_frac: 0.0,
            rs_prev: [0, 0],
            rs_started: false,
            rs_queue: std::collections::VecDeque::new(),
            fm_latch: [0; 2],
            timer_a_due: None,
            timer_b_due: None,
            timer_a_period: 4_096,
            timer_b_period: 16_384,
            eos_status: 0,
            flag_mask: 0xBF,
            timer_a_hi: 0,
            timer_a_lo: 0,
            timer_a_enabled: false,
            timer_b_enabled: false,
            timer_a_flag: false,
            timer_b_flag: false,
            now: 0,
            busy_until: 0,
        }
    }

    // ---------------------------------------------------------------- bus side

    /// The register address last latched on `bank` (0 = ports $04/$05, 1 = $06/$07). Diagnostics:
    /// the sound board needs it to name the register a write is going to.
    pub fn latched_addr(&self, bank: usize) -> u8 {
        self.addr[bank & 1]
    }

    /// Register write with the sample ROM available. ADPCM-B's `$18` data register has a side effect
    /// that reads the ROM (ymfm `adpcm_b_channel::read_ram`), so the write path needs it; callers that
    /// have no ROM (unit tests) can use [`write`], which passes an empty slice.
    pub fn write_with_rom(&mut self, port: u8, value: u8, adpcm_rom: &[u8]) {
        let chip = ((port >> 1) & 1) as usize;
        if port & 1 == 0 {
            self.addr[chip] = value;
            return;
        }
        let reg = self.addr[chip] as usize;
        // `KOF98_YM_TRACE2=1`: the handful of registers that decide whether anything is audible.
        // `$28` is FM key-on, `$11` ADPCM-B pan, `$1B` ADPCM-B level, `$19/$1A` its rate.
        if std::env::var_os("KOF98_YM_TRACE2").is_some()
            && matches!(reg, 0x28 | 0x11 | 0x19 | 0x1A | 0x1B | 0x16 | 0x17)
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            if n < 48 {
                eprintln!("[ym2] bank{chip} ${reg:02x} = {value:#04x}");
            }
        }
        if std::env::var_os("KOF98_YM_TRACE").is_some() && matches!(reg, 0x24 | 0x25 | 0x26 | 0x27)
        {
            eprintln!("[ym] bank{chip} port{port} ${reg:02x} = {value:#04x}");
        }
        // The `$A0-$AF` frequency registers are written as latched pairs, so `write_fm` owns the
        // register file for them: an upper-half write must not overwrite the applied value there.
        if !(0xA0..=0xAF).contains(&reg) {
            self.regs[chip][reg] = value;
        }
        if reg == 0x28 {
            self.stats.keyon_vals[value as usize] += 1;
        }
        // ymfm marks the chip busy for `32 * prescale` chip clocks after every data write; at 8 MHz
        // that is 192 chip clocks = 96 Z80 clocks.
        self.busy_until = self.now + 96;
        self.reg_writes[chip][reg] += 1;
        if chip == 0 {
            self.write_low_bank(reg, value, adpcm_rom);
        } else {
            self.write_high_bank(reg, value);
        }
    }

    /// Register write without a sample ROM (unit tests, and any caller that does not play samples).
    pub fn write(&mut self, port: u8, value: u8) {
        self.write_with_rom(port, value, &[]);
    }

    /// Lower bank (ports 0/1): SSG at `$00-$0D`, ADPCM-B at `$10-$1B`, FM elsewhere.
    fn write_low_bank(&mut self, reg: usize, value: u8, adpcm_rom: &[u8]) {
        match reg {
            0x00..=0x0D => {
                self.stats.ssg += 1;
                self.write_ssg(reg, value)
            }
            0x10..=0x1B => {
                self.stats.adpcm_b += 1;
                self.write_adpcm_b(reg & 0x0F, value, adpcm_rom)
            }
            0x27 => {
                // OPNA timer control, matching ymfm `fm_engine_base::engine_mode_write`:
                //   bit0/1 = load timer A/B, bit2/3 = enable its IRQ, bit4/5 = reset its flag.
                // Bits 6/7 are CSM / multi-frequency, *not* load bits. A load bit arms the timer only
                // when it is not already running; writing load=0 stops it (ymfm's `update_timer`).
                if std::env::var_os("KOF98_YM_TRACE").is_some() {
                    eprintln!(
                        "[ym] $27 = {value:#04x} (A period {} B period {})",
                        self.timer_a_period, self.timer_b_period
                    );
                }
                if value & 0x01 != 0 {
                    if self.timer_a_due.is_none() {
                        self.timer_a_due = Some(self.now + self.timer_a_period.max(1));
                    }
                } else {
                    self.timer_a_due = None;
                }
                if value & 0x02 != 0 {
                    if self.timer_b_due.is_none() {
                        self.timer_b_due = Some(self.now + self.timer_b_period.max(1));
                    }
                } else {
                    self.timer_b_due = None;
                }
                self.timer_a_enabled = value & 0x04 != 0;
                self.timer_b_enabled = value & 0x08 != 0;
                if value & 0x10 != 0 {
                    self.timer_a_flag = false;
                }
                if value & 0x20 != 0 {
                    self.timer_b_flag = false;
                }
            }
            // OPN-B timer periods live in $24/$25 (timer A: high 8 bits + low 2) and $26 (timer B).
            // $30/$31 are FM DT/MULT and used to be mistaken for the period registers here, which is
            // why the period never moved off its default.
            //
            // Unit: `tick` counts Z80 clocks (4 MHz). ymfm arms `(1024 - value) * OPERATORS(24) *
            // prescale(6)` **chip** clocks (8 MHz), i.e. 144/2 = 72 Z80 clocks per step; timer B has
            // an extra *16. The old `*4` / `*64` made timer A fire ~18x too often, so the driver sat in
            // a status-poll loop (204,969 `$27` writes over 68 s against MAME's 175) and never played
            // its sequencer.
            0x24 => {
                self.timer_a_hi = value;
                let na = ((self.timer_a_hi as u64) << 2) | self.timer_a_lo as u64;
                self.timer_a_period = (1024u64.saturating_sub(na)) * 72;
            }
            0x25 => {
                self.timer_a_lo = value & 0x03;
                let na = ((self.timer_a_hi as u64) << 2) | self.timer_a_lo as u64;
                self.timer_a_period = (1024u64.saturating_sub(na)) * 72;
            }
            0x26 => self.timer_b_period = (256u64.saturating_sub(value as u64)) * 1152,
            // $20-$2F FM, $30+ already handled above where they are timers, $40-$BF FM.
            0x1C => {
                // EOS flag reset (ymfm `ym2610::write_data`): the written bits mask and clear the ADPCM
                // status. KOF '98 writes this constantly while it waits for a segment to finish.
                self.flag_mask = !value & 0xBF;
                self.eos_status &= !(value & 0xBF);
            }
            0x20..=0x27 => {} // LFO / timer control (separately handled above)
            0x28..=0x2A => {
                // Key on/off, decoded exactly as ymfm does (`opn_registers_base::write`):
                //   bits 0-1 = channel inside the bank, bit 2 = bank (channels 1-3 / 4-6),
                //   bits 4-7 = operator mask. Bits 0-1 == 3 is not a channel and is ignored.
                //
                // The previous decode read bits 0-3 as "slots of channel N" and bits 4-7 as "slots of
                // N+3". Every KOF '98 key-on therefore landed on channel 4 and only the first one
                // registered, so FM stayed silent for a whole run except one note.
                let ch_low = (value & 3) as usize;
                if ch_low != 3 {
                    let ch = ch_low + (((value >> 2) & 1) as usize) * 3;
                    // ymfm re-caches the operator data on key-on (`prepare`/`cache_operator_data`),
                    // which is what fills `eg_rate`/`eg_sustain` for the envelope.
                    self.cache_operator(ch);
                    self.fm_modified = true;
                    let mask = (value >> 4) & 0x0F;
                    let on = mask != 0;
                    if on != self.fm[ch].keyed {
                        self.stats.fm_keyons += on as u64;
                        self.fm[ch].keyed = on;
                    }
                    for (op, slot) in [0, 1, 2, 3].iter().enumerate() {
                        let slot_on = mask & (1 << slot) != 0;
                        let o = &mut self.fm[ch].ops[op];
                        if slot_on && !o.keyed {
                            o.keyed = true;
                            o.state = 0; // ymfm `start_attack`
                            o.phase = 0; // ymfm resets the phase on a key-on
                                         // A rate of 62/63 jumps the attenuation to 0 immediately.
                            if o.eg_rate[0] >= 62 {
                                o.env = 0;
                            }
                        } else if !slot_on && o.keyed {
                            o.keyed = false;
                            o.state = 3; // ymfm `start_release`
                        }
                    }
                    // `KOF98_YM_TRACE`: what the note actually is. A pitch that never changes while
                    // MAME's does means the fnum/block writes are not reaching this channel.
                    if on
                        && std::env::var_os("KOF98_YM_TRACE").is_some()
                        && self.stats.fm_keyons < 40
                    {
                        let c = &self.fm[ch];
                        eprintln!(
                            "[ym] key-on ch{ch} fnum={} block={} mult={:?} pan={:#04x} alg={} fb={} ar={:?} dr={:?} sr={:?} sl={:?} rr={:?} tl={:?}",
                            c.fnum, c.block, c.multiple, c.pan, c.algorithm, c.feedback, c.ar, c.dr, c.sr, c.sl, c.rr, c.tl
                        );
                    }
                }
            }
            0x2B..=0x2F => {}
            0x30..=0xFF => {
                self.stats.fm += 1;
                self.write_fm(reg, value, 0)
            }
            _ => {}
        }
    }

    /// Upper bank (ports 2/3): ADPCM-A at `$00-$2F`, FM elsewhere.
    fn write_high_bank(&mut self, reg: usize, value: u8) {
        match reg {
            0x00..=0x2F => {
                self.stats.adpcm_a += 1;
                self.write_adpcm_a(reg, value)
            }
            0x30..=0xFF => {
                self.stats.fm += 1;
                self.write_fm(reg, value, 1)
            }
            _ => {}
        }
    }

    /// Advance the timers to `cycles`; true when one expires (the chip's IRQ line rises).
    pub fn tick(&mut self, cycles: u64) -> bool {
        self.now = cycles;
        let mut fired = false;
        // Re-arm relative to *now*, as ymfm does (`update_timer` calls `ymfm_set_timer` with the
        // period from the current time). Scheduling `due + period` catches up after a stall, so a
        // driver that reads status -> resets the flag -> reads again saw the flag set again at once
        // and polled ~167 times a second (MAME: ~1 per frame).
        if let Some(due) = self.timer_a_due {
            if cycles >= due {
                // ymfm sets the status bit only while the timer's IRQ is enabled
                // (`engine_timer_expired`), but re-arms the timer regardless.
                if self.timer_a_enabled {
                    self.timer_a_flag = true;
                    fired = true;
                }
                self.timer_a_due = Some(cycles + self.timer_a_period.max(1));
            }
        }
        if let Some(due) = self.timer_b_due {
            if cycles >= due {
                if self.timer_b_enabled {
                    self.timer_b_flag = true;
                    fired = true;
                }
                self.timer_b_due = Some(cycles + self.timer_b_period.max(1));
            }
        }
        fired
    }

    /// The IRQ is **level**: the Z80 takes an interrupt while either timer flag is set, and the
    /// driver clears the flag by writing `$27`. `neogeorecomp/src/audio.c` does exactly this
    /// (`int_pending = (status & 3) != 0` before every step). The old edge model asserted the line
    /// once per expiry and the driver's main loop then had to poll status instead.
    pub fn irq_line(&self) -> bool {
        self.timer_a_flag || self.timer_b_flag
    }

    /// Bit 0 busy (never), bits 0/1 = timer A/B expired, bit 7 = the IRQ line. The flags stay set
    /// until `$27` resets them, exactly like the chip.
    pub fn status(&mut self, port: u8, cycles: u64) -> u8 {
        // Expire anything that is due *now* so a status poll sees it even between ticks.
        let _ = self.tick(cycles);
        // Port 2 is the ADPCM status port (ymfm `ym2610::read_status_hi`).
        if port & 3 == 2 {
            return self.eos_status & self.flag_mask;
        }
        let mut v = 0u8;
        if self.timer_a_flag {
            v |= 0x01;
        }
        if self.timer_b_flag {
            v |= 0x02;
        }
        if cycles < self.busy_until {
            // The reference model keeps the busy bit clear (`neogeorecomp/src/audio.c`:
            // "busy flag always clear"), and MAME's driver only ever reads `$00`-`$03` here. The
            // bit is left out entirely: with it set the driver's poll loop took a different branch
            // and programmed only timer A.
            let _ = cycles;
        }
        if std::env::var_os("KOF98_YM_TRACE").is_some() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            if n < 24 || n % 20000 == 0 {
                eprintln!(
                    "[ym] status#{n} port={port} -> {v:#04x} (A flag {} en {} due {:?} period {} | B flag {} en {})",
                    self.timer_a_flag, self.timer_a_enabled, self.timer_a_due, self.timer_a_period,
                    self.timer_b_flag, self.timer_b_enabled
                );
            }
        }
        v
    }

    /// The last value written to the given registers of a bank (diagnostics).
    pub fn reg_values(&self, bank: usize, regs: &[usize]) -> Vec<u8> {
        regs.iter().map(|&r| self.regs[bank][r & 0xFF]).collect()
    }

    // ---------------------------------------------------------------- SSG

    fn write_ssg(&mut self, reg: usize, value: u8) {
        // The SSG is a passive register file (`self.regs[0][0..0x10]`), read by `ssg_output`. The one
        // active write is the envelope-shape register `$0D`, which resets the envelope generator.
        let _ = value;
        if reg == 0x0D {
            self.ssg_envelope_state = 0;
        }
    }

    // ---- SSG (ymfm `ssg_engine` + `ssg_resampler::resample_2_9`), ported exactly ----

    fn ssg_tone_period(&self, ch: usize) -> u32 {
        (self.regs[0][ch * 2] as u32) | (((self.regs[0][ch * 2 + 1] & 0x0F) as u32) << 8)
    }
    fn ssg_noise_period(&self) -> u32 {
        (self.regs[0][0x06] & 0x1F) as u32
    }
    fn ssg_envelope_period(&self) -> u32 {
        (self.regs[0][0x0B] as u32) | ((self.regs[0][0x0C] as u32) << 8)
    }

    /// ymfm `ssg_engine::clock`: advance the three tone counters, the noise LFSR and the envelope.
    fn ssg_clock(&mut self) {
        for ch in 0..3 {
            self.ssg_tone_count[ch] = self.ssg_tone_count[ch].wrapping_add(1);
            if self.ssg_tone_count[ch] >= self.ssg_tone_period(ch) {
                self.ssg_tone_state[ch] ^= 1;
                self.ssg_tone_count[ch] = 0;
            }
        }
        self.ssg_noise_count = self.ssg_noise_count.wrapping_add(1);
        if (self.ssg_noise_count >> 1) >= self.ssg_noise_period() && self.ssg_noise_count != 1 {
            self.ssg_noise_state ^=
                ((self.ssg_noise_state & 1) ^ ((self.ssg_noise_state >> 3) & 1)) << 17;
            self.ssg_noise_state >>= 1;
            self.ssg_noise_count = 0;
        }
        self.ssg_envelope_count = self.ssg_envelope_count.wrapping_add(1);
        if self.ssg_envelope_count >= self.ssg_envelope_period() {
            self.ssg_envelope_state = self.ssg_envelope_state.wrapping_add(1);
            self.ssg_envelope_count = 0;
        }
    }

    /// ymfm `ssg_engine::output`: per-channel amplitude from the 32-entry table.
    fn ssg_output(&mut self) -> [i32; 3] {
        let shape = self.regs[0][0x0D];
        let hold = (shape & 1) as u32;
        let alternate = ((shape >> 1) & 1) as u32;
        let attack = ((shape >> 2) & 1) as u32;
        let cont = ((shape >> 3) & 1) as u32;
        let env_state = self.ssg_envelope_state;
        let env_volume: u32;
        if (hold | (cont ^ 1)) != 0 && env_state >= 32 {
            self.ssg_envelope_state = 32;
            env_volume = if ((attack ^ alternate) & cont) != 0 {
                31
            } else {
                0
            };
        } else {
            let mut a = attack;
            if alternate != 0 {
                a ^= (env_state >> 5) & 1;
            }
            env_volume = (env_state & 31) ^ if a != 0 { 0 } else { 31 };
        }
        let mixer = self.regs[0][0x07];
        let mut out = [0i32; 3];
        for ch in 0..3 {
            let noise_on = ((mixer >> (3 + ch)) & 1) as u32 | (self.ssg_noise_state & 1);
            let tone_on = ((mixer >> ch) & 1) as u32 | self.ssg_tone_state[ch];
            let volume = if (noise_on & tone_on) == 0 {
                0
            } else if ((self.regs[0][8 + ch] >> 4) & 1) != 0 {
                env_volume
            } else {
                let mut v = (self.regs[0][8 + ch] & 0x0F) as u32 * 2;
                if v != 0 {
                    v |= 1;
                }
                v
            };
            out[ch] = SSG_AMPLITUDES[volume as usize] as i32;
        }
        out
    }

    /// Diagnostic: advance only the SSG path for `samples` chip samples and return each output
    /// sample's SSG value (ymfm's `output.data[2]`), for the bit-exact comparison harness.
    pub fn ssg_trace(&mut self, samples: usize) -> Vec<i32> {
        (0..samples).map(|_| self.ssg_resample_step()).collect()
    }

    fn ssg_clock_and_add(&mut self, sum: &mut [i32; 3], scale: i32) {
        self.ssg_clock();
        self.ssg_last = self.ssg_output();
        for i in 0..3 {
            sum[i] += self.ssg_last[i] * scale;
        }
    }

    /// One output sample of ymfm's `resample_2_9` (MED fidelity): 9 SSG clocks per 2 output samples,
    /// `MixTo1` so the three tone channels sum with a 2/3 factor and divide by 9.
    fn ssg_resample_step(&mut self) -> i32 {
        let mut sum = [0i32; 3];
        let odd = (self.ssg_sampindex & 1) != 0;
        if odd {
            for i in 0..3 {
                sum[i] += self.ssg_last[i];
            }
        }
        for _ in 0..4 {
            self.ssg_clock_and_add(&mut sum, 2);
        }
        if !odd {
            self.ssg_clock_and_add(&mut sum, 1);
        }
        self.ssg_sampindex = self.ssg_sampindex.wrapping_add(1);
        (sum[0] + sum[1] + sum[2]) * 2 / (3 * 9)
    }

    // ---------------------------------------------------------------- ADPCM-A

    fn write_adpcm_a(&mut self, reg: usize, value: u8) {
        if std::env::var_os("KOF98_YM_TRACE").is_some() && (0x08..=0x0d).contains(&reg) {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            if n < 12 {
                eprintln!("[ym] ADPCM-A level/pan ${reg:02x} = {value:#04x}");
            }
        }
        if reg == 0x00 {
            // Bit 7 set means "key off the masked channels", clear means "key on".
            let off = value & 0x80 != 0;
            for ch in 0..6 {
                if value & (1 << ch) != 0 {
                    if !off {
                        self.stats.adpcm_a_keyons += 1;
                        if std::env::var_os("KOF98_A_TRACE").is_some() {
                            eprintln!(
                                "[a] key-on ch{ch} n={} start=${:06x} end=${:06x} level=${:02x} pan={} tick={}",
                                self.stats.adpcm_a_keyons,
                                self.adpcm_start(ch) << ADPCM_ADDRESS_SHIFT,
                                (self.adpcm_end(ch) + 1) << ADPCM_ADDRESS_SHIFT,
                                self.adpcm_level(ch),
                                self.adpcm_pan(ch),
                                self.ticks
                            );
                        }
                    }
                    if off {
                        self.adpcm_a[ch].playing = false;
                    } else {
                        // A start address register is in 256-byte units (`<< ADPCM_ADDRESS_SHIFT`).
                        let start = self.adpcm_start(ch) << ADPCM_ADDRESS_SHIFT;
                        self.adpcm_a[ch] = AdpcmA {
                            playing: true,
                            address: start,
                            ..AdpcmA::default()
                        };
                    }
                }
            }
            return;
        }
        // Everything else is stored in the register file and read when it is needed.
    }

    fn adpcm_start(&self, ch: usize) -> usize {
        self.regs[1][0x10 + ch] as usize | ((self.regs[1][0x18 + ch] as usize) << 8)
    }

    fn adpcm_end(&self, ch: usize) -> usize {
        self.regs[1][0x20 + ch] as usize | ((self.regs[1][0x28 + ch] as usize) << 8)
    }

    fn adpcm_level(&self, ch: usize) -> u8 {
        self.regs[1][0x08 + ch] & 0x1F
    }

    /// ADPCM-A global level (`$101`, bits 0..5). Like the per-channel level it is an *attenuation*:
    /// both are XORed with their maximum before use (ymfm `adpcm_a_channel::output`).
    fn adpcm_total_level(&self) -> u8 {
        self.regs[1][0x01] & 0x3F
    }

    fn adpcm_pan(&self, ch: usize) -> u8 {
        self.regs[1][0x08 + ch] >> 6
    }

    // ---------------------------------------------------------------- ADPCM-B

    /// ADPCM-B control/data writes. `$10` (internal `$00`) is the control word; the YM2610 forces
    /// `data | $20 & ~$40` on it (ymfm `ym2610::write_data`): external-ROM mode on, recording off.
    fn write_adpcm_b(&mut self, reg: usize, value: u8, rom: &[u8]) {
        let value = if reg == 0x00 {
            (value | 0x20) & !0x40
        } else {
            value
        };
        if reg == 0x00 && std::env::var_os("KOF98_YM_TRACE").is_some() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            if N.fetch_add(1, Ordering::Relaxed) < 12 {
                eprintln!("[ym] ADPCM-B control $10 = {value:#04x}");
            }
        }
        if std::env::var_os("KOF98_B_TRACE").is_some() && reg != 0x00 {
            eprintln!("[b] ${:02x} = ${:02x}", reg, value);
        }
        let keyon = reg == 0x00 && value & 0x80 != 0 && value & 0x01 == 0;
        self.stats.adpcm_b_keyons += keyon as u64;
        if keyon && std::env::var_os("KOF98_B_TRACE").is_some() {
            eprintln!(
                "[b] key-on start=${:06x} end=${:06x} level=${:02x} pan=${:02x} n={}",
                self.adpcm_b.start() << ADPCM_ADDRESS_SHIFT,
                ((self.adpcm_b.end() + 1) << ADPCM_ADDRESS_SHIFT).saturating_sub(1),
                self.adpcm_b.regs[0x0B],
                self.adpcm_b.regs[0x01],
                self.stats.adpcm_b_keyons
            );
        }
        self.adpcm_b.write(reg, value, rom);
    }

    // ---------------------------------------------------------------- FM registers

    /// FM register write. `reg` is the offset inside the FM block (`$30-$BF`); `bank` is 0 for
    /// channels 1-3 (low ports) and 1 for channels 4-6 (upper ports).
    ///
    /// The operator registers are laid out as `base + op*4 + ch` for ops 1..4 (`$30-$8F`), and the
    /// per-channel ones as `base + ch` (`$A0-$BF`).
    fn write_fm(&mut self, reg: usize, value: u8, bank: usize) {
        if !(0x30..=0xBF).contains(&reg) {
            return;
        }
        self.fm_modified = true;
        let base = bank * 3;
        let ops_block = |base_reg: usize| -> Option<(usize, usize)> {
            if !(base_reg..base_reg + 0x10).contains(&reg) {
                return None;
            }
            let rel = reg - base_reg;
            let op = rel >> 2;
            let ch = rel & 3;
            (ch < 3).then_some((base + ch, op))
        };
        if let Some((ch, op)) = ops_block(0x30) {
            self.fm[ch].multiple[op] = value & 0x0F;
            self.fm[ch].detune[op] = ((value >> 4) & 7) as i8;
            return;
        }
        if let Some((ch, op)) = ops_block(0x40) {
            self.fm[ch].tl[op] = value & 0x7F;
            return;
        }
        if let Some((ch, op)) = ops_block(0x50) {
            self.fm[ch].ar[op] = value & 0x1F;
            // Bits 6..7 are the key-scale rate, which adjusts the effective EG rate.
            self.fm[ch].ksr[op] = value >> 6;
            return;
        }
        if let Some((ch, op)) = ops_block(0x60) {
            self.fm[ch].dr[op] = value & 0x1F;
            // Bit 7 is the per-operator LFO AM enable (ymfm `op_lfo_am_enable`).
            self.fm[ch].am_enable[op] = value & 0x80 != 0;
            return;
        }
        if let Some((ch, op)) = ops_block(0x70) {
            self.fm[ch].sr[op] = value & 0x1F;
            return;
        }
        if let Some((ch, op)) = ops_block(0x80) {
            self.fm[ch].sl[op] = value >> 4;
            self.fm[ch].rr[op] = value & 0x0F;
            return;
        }
        // `$A0-$AF` (both banks) are written as latched pairs (ymfm `opn_registers_base::write`):
        // an upper-half write (`$A4-$A6`) only latches, and the value reaches the register when
        // the matching lower-half byte (`$A0-$A2`) is written. That is how the real OPN behaves —
        // a driver that writes `$A0` *after* `$A4` really does keep the old block, four octaves
        // below what the register bytes naively imply.
        if (0xA0..=0xAF).contains(&reg) {
            if reg & 3 == 3 {
                // $A3/$A7/$AB/$AF: no such register on any OPN.
                return;
            }
            let slot = (reg >> 3) & 1;
            if reg & 4 != 0 {
                // Upper half: latch only (ymfm keeps just the low 6 bits).
                self.fm_latch[slot] = value & 0x3F;
            } else {
                // Lower half: the byte lands, and the latched upper half is applied alongside it.
                self.regs[bank][reg] = value;
                let hi = self.fm_latch[slot];
                self.regs[bank][reg | 4] = hi;
                // `$A8-$AA`/`$AC-$AE` are the OPNB multi-frequency registers, not a channel pair.
                if slot == 0 {
                    let ch = base + (reg & 3);
                    // ymfm packs `block_freq = (($A4 & 0x3f) << 8) | $A0`: fnum is 11 bits, its low 8
                    // from `$A0`; `$A4` bits 0-2 are fnum 8-10 and bits 3-5 the 3-bit block.
                    let v = hi as u16;
                    self.fm[ch].block = ((v >> 3) & 7) as u8;
                    self.fm[ch].fnum = (value as u16) | ((v & 0x07) << 8);
                }
            }
            return;
        }
        match reg {
            0xB0..=0xB2 => {
                // Feedback and algorithm. Key on/off is *not* here on this chip: it is the `$28-$2A`
                // pair (one register per low channel, bit 3 / bit 7), handled in `write_low_bank`.
                let ch = base + (reg - 0xB0);
                self.fm[ch].feedback = (value >> 3) & 7;
                self.fm[ch].algorithm = value & 7;
            }
            0xB4..=0xB6 => {
                let ch = base + (reg - 0xB4);
                self.fm[ch].pan = value & 0xC0;
                // Bits 4-5 are the AM sensitivity, bits 0-2 the PM sensitivity (ymfm `$B4`).
                self.fm[ch].am_sens = (value >> 4) & 3;
                self.fm[ch].pm_sens = value & 7;
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- synthesis

    /// ymfm `abs_sin_attenuation`: 4.8 log-sine of one quarter wave, mirrored for the second
    /// quarter when bit 8 is set (a value 0..=0x7fff, no sign).
    fn abs_sin_attenuation(input: u32) -> u16 {
        let mut i = input;
        if i & 0x100 != 0 {
            i = !i;
        }
        S_SIN_TABLE[(i & 0xff) as usize]
    }

    /// ymfm's 1024-entry waveform: `abs_sin_attenuation(i)` with the sign of the second half in bit 15.
    fn waveform_at(index: u32) -> u32 {
        (Self::abs_sin_attenuation(index) as u32) | (((index >> 9) & 1) << 15)
    }

    /// ymfm `cache_operator_data`: fill each operator's cached phase step, levels and EG rates.
    /// Called on key-on and after any register that feeds the cache is written.
    fn cache_operator(&mut self, ch: usize) {
        let c = self.fm[ch];
        let block_freq = ((c.block as u32) << 11) | (c.fnum as u32 & 0x7FF);
        // 5-bit keycode: top 4 bits of block/fnum, plus the "gappy" mix bit from 0xfe80.
        let keycode =
            (((block_freq >> 10) & 0xF) << 1) | ((0xfe80u32 >> ((block_freq >> 7) & 0xF)) & 1);
        // `compute_phase_step` with no LFO: (fnum<<block)>>2, plus detune, clamp 17 bits, *multiple>>1.
        let fnum = (block_freq & 0x7FF) << 1;
        let block = (block_freq >> 11) & 7;
        let base_step = (fnum << block) >> 2;
        for op in 0..4 {
            let d = c.detune[op] as i32 & 7;
            let adj = S_DETUNE[keycode as usize][(d & 3) as usize];
            let detune = if d & 4 != 0 { -adj } else { adj };
            let multiple = {
                let m = (c.multiple[op] as u32) * 2;
                if m == 0 {
                    1
                } else {
                    m
                }
            };
            let ps = base_step.wrapping_add(detune as u32) & 0x1ffff;
            let ps = ps.wrapping_mul(multiple) >> 1;
            let total_level = (c.tl[op] as u32) << 3;
            let mut eg_sustain = c.sl[op] as u32;
            eg_sustain |= (eg_sustain + 1) & 0x10;
            eg_sustain <<= 5;
            let ksrval = keycode >> (c.ksr[op] as u32 ^ 3);
            let eff = |raw: u32| -> u32 {
                if raw == 0 {
                    0
                } else {
                    (raw + ksrval).min(63)
                }
            };
            let o = &mut self.fm[ch].ops[op];
            o.phase_step = ps;
            // ymfm caches `PHASE_STEP_DYNAMIC` instead of a step when the channel's PM sensitivity is
            // non-zero: the step then depends on the LFO's signed 5-bit PM value, per sample.
            o.pm_dynamic = c.pm_sens != 0;
            o.cached_detune = detune;
            o.cached_multiple = multiple;
            o.total_level = total_level;
            o.eg_sustain = eg_sustain;
            o.eg_rate[0] = eff((c.ar[op] as u32) * 2);
            o.eg_rate[1] = eff((c.dr[op] as u32) * 2);
            o.eg_rate[2] = eff((c.sr[op] as u32) * 2);
            o.eg_rate[3] = eff((c.rr[op] as u32) * 4 + 2);
        }
    }

    /// ymfm `clock_noise_and_lfo`, OPN half: advance the LFO counter and return the signed 5-bit
    /// raw PM value. When the LFO is off the counter is held at 0 and AM sits at `0x3f` — ymfm keeps
    /// that even for a disabled LFO, because a channel with AM enabled then gets *that* attenuation
    /// added (some Mega Drive music depends on it).
    fn clock_noise_and_lfo(&mut self) -> i32 {
        let enable = self.regs[0][0x22] & 0x08 != 0;
        let rate = (self.regs[0][0x22] & 0x07) as usize;
        if !enable {
            self.lfo_counter = 0;
            self.lfo_am = 0x3f;
            return 0;
        }
        // Clock dividers derived from the published LFO rates (7-bit value).
        const LFO_MAX_COUNT: [u32; 8] = [109, 78, 72, 68, 63, 45, 9, 6];
        let subcount = self.lfo_counter & 0xFF;
        self.lfo_counter = self.lfo_counter.wrapping_add(1);
        if subcount >= LFO_MAX_COUNT[rate] {
            // ymfm uses `0x101 - subcount` (an off-by-one the hardware shows against the datasheet).
            self.lfo_counter = self.lfo_counter.wrapping_add(0x101 - subcount);
        }
        // AM is 7 bits at bit 8; the first half of the period is inverted.
        self.lfo_am = (self.lfo_counter >> 8) & 0x3F;
        if (self.lfo_counter >> 14) & 1 == 0 {
            self.lfo_am ^= 0x3F;
        }
        // PM is 5 bits at bit 10: low 3 bits, reflected by bit 13, negated by bit 14.
        let mut pm = ((self.lfo_counter >> 10) & 7) as i32;
        if (self.lfo_counter >> 13) & 1 != 0 {
            pm ^= 7;
        }
        if (self.lfo_counter >> 14) & 1 != 0 {
            -pm
        } else {
            pm
        }
    }

    /// ymfm `lfo_am_offset`: the AM sensitivity picks a shift of `[0, 1.4, 5.9, 11.8] dB`.
    fn lfo_am_offset(&self, ch: usize) -> u32 {
        let am_shift = (1u32 << (self.fm[ch].am_sens ^ 3)) - 1;
        (self.lfo_am << 1) >> am_shift
    }

    /// ymfm `opn_lfo_pm_phase_adjustment`: a signed adjustment to the 11-bit F-number, from the top 7
    /// bits of `block_freq`, the 3-bit PM depth and the raw PM value.
    fn lfo_pm_adjustment(fnum_bits: u32, pm_sensitivity: u32, lfo_raw_pm: i32) -> i32 {
        // Two 4-bit shift counts packed per entry: a cheap multiply by a 0-2 bit constant.
        const SHIFTS: [[u8; 8]; 8] = [
            [0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77],
            [0x77, 0x77, 0x77, 0x77, 0x72, 0x72, 0x72, 0x72],
            [0x77, 0x77, 0x77, 0x72, 0x72, 0x72, 0x17, 0x17],
            [0x77, 0x77, 0x72, 0x72, 0x17, 0x17, 0x12, 0x12],
            [0x77, 0x77, 0x72, 0x17, 0x17, 0x17, 0x12, 0x07],
            [0x77, 0x77, 0x17, 0x12, 0x07, 0x07, 0x02, 0x01],
            [0x77, 0x77, 0x17, 0x12, 0x07, 0x07, 0x02, 0x01],
            [0x77, 0x77, 0x17, 0x12, 0x07, 0x07, 0x02, 0x01],
        ];
        let abs_pm = lfo_raw_pm.unsigned_abs();
        let shifts = SHIFTS[pm_sensitivity as usize][(abs_pm & 7) as usize];
        let mut adjust =
            (fnum_bits >> (shifts & 0x0F)) as i32 + (fnum_bits >> (shifts >> 4)) as i32;
        if pm_sensitivity > 5 {
            adjust <<= pm_sensitivity - 5;
        }
        adjust >>= 2;
        if lfo_raw_pm < 0 {
            -adjust
        } else {
            adjust
        }
    }

    /// ymfm `compute_phase_step` with a live LFO: used only for channels whose PM sensitivity is
    /// non-zero (`pm_dynamic`), since the step then changes every sample.
    fn compute_phase_step(&self, ch: usize, op: usize, lfo_raw_pm: i32) -> u32 {
        let c = &self.fm[ch];
        let block_freq = ((c.block as u32) << 11) | (c.fnum as u32 & 0x7FF);
        let mut fnum = (block_freq & 0x7FF) << 1;
        let pm_sensitivity = c.pm_sens as u32;
        if pm_sensitivity != 0 {
            fnum = fnum.wrapping_add(Self::lfo_pm_adjustment(
                (block_freq >> 4) & 0x7F,
                pm_sensitivity,
                lfo_raw_pm,
            ) as u32);
            fnum &= 0xFFF;
        }
        let block = (block_freq >> 11) & 7;
        let mut ps = (fnum << block) >> 2;
        ps = ps.wrapping_add(c.ops[op].cached_detune as u32) & 0x1FFFF;
        (ps.wrapping_mul(c.ops[op].cached_multiple)) >> 1
    }

    /// ymfm `clock_envelope`: advance one EG. `env_counter` is already `m_env_counter >> 2`.
    fn clock_envelope(&mut self, ch: usize, op: usize, env_counter: u32) {
        {
            let o = &mut self.fm[ch].ops[op];
            if o.state == 0 && o.env == 0 {
                o.state = 1;
            }
            if o.state == 1 && o.env >= o.eg_sustain {
                o.state = 2;
            }
        }
        let o = &mut self.fm[ch].ops[op];
        let state = o.state as usize;
        let rate = o.eg_rate[state];
        let rate_shift = rate >> 2;
        let counter = env_counter << rate_shift;
        if counter & 0x7FF != 0 {
            return;
        }
        let index = (counter >> if rate_shift <= 11 { 11 } else { rate_shift }) & 7;
        let increment = attenuation_increment(rate, index);
        if state == 0 {
            if rate < 62 {
                let env = o.env as i32;
                let step = ((-(env + 1)) * increment as i32) >> 4;
                o.env = (env + step).clamp(0, 0x3FF) as u32;
            }
        } else {
            o.env = (o.env + increment).min(0x3FF);
        }
    }

    /// ymfm `envelope_attenuation`: the envelope (EG shift 0) plus total level, clamped to 0x3ff.
    /// No SSG-EG and no LFO AM on this path.
    fn envelope_attenuation(&self, ch: usize, op: usize, am_offset: u32) -> u32 {
        let o = &self.fm[ch].ops[op];
        let mut result = o.env;
        // LFO AM is added only for operators that enable it (`$60` bit 7).
        if self.fm[ch].am_enable[op] {
            result += am_offset;
        }
        (result + o.total_level).min(0x3FF)
    }

    /// ymfm `compute_volume`: log-sine waveform + envelope attenuation, converted to a 13-bit signed
    /// volume (`attenuation_to_volume`) with the sign from bit 15 of the waveform entry.
    fn compute_volume(&self, ch: usize, op: usize, phase: i32, am_offset: u32) -> i32 {
        let o = &self.fm[ch].ops[op];
        if o.env > 0x380 {
            return 0;
        }
        let sin = Self::waveform_at((phase as u32) & 0x3FF);
        let env_atten = self.envelope_attenuation(ch, op, am_offset) << 2;
        let result = attenuation_to_volume((sin & 0x7fff) + env_atten) as i32;
        if sin & 0x8000 != 0 {
            -result
        } else {
            result
        }
    }

    /// ymfm `fm_channel::output_4op`: combine the four operators per the algorithm, `rshift` applied.
    fn fm_channel_out(&mut self, ch: usize, rshift: u32, clipmax: i32) -> i32 {
        // The LFO AM amount is the same for every operator of the channel (ymfm computes it once in
        // `output_2op`/`output_4op`).
        let am_offset = self.lfo_am_offset(ch);
        let fb = self.fm[ch].feedback as u32;
        let mut opmod = 0i32;
        if fb != 0 {
            opmod = (self.fm[ch].fb_hist[0] + self.fm[ch].fb_hist[1]) >> (10 - fb);
        }
        let alg = (self.fm[ch].algorithm & 7) as usize;
        let ops = ALGORITHM_OPS[alg];
        let p1 = (self.fm[ch].ops[0].phase >> 10) as i32 + opmod;
        let op1 = self.compute_volume(ch, 0, p1, am_offset);
        self.fm[ch].fb_in = op1;
        if self.fm[ch].pan & 0xC0 == 0 {
            return 0;
        }
        let mut opout = [0i32; 8];
        opout[1] = op1;
        let p2 = (self.fm[ch].ops[1].phase >> 10) as i32 + (opout[(ops & 1) as usize] >> 1);
        opout[2] = self.compute_volume(ch, 1, p2, am_offset);
        opout[5] = opout[1] + opout[2];
        let p3 = (self.fm[ch].ops[2].phase >> 10) as i32 + (opout[((ops >> 1) & 7) as usize] >> 1);
        opout[3] = self.compute_volume(ch, 2, p3, am_offset);
        opout[6] = opout[1] + opout[3];
        opout[7] = opout[2] + opout[3];
        let p4 = (self.fm[ch].ops[3].phase >> 10) as i32 + (opout[((ops >> 4) & 7) as usize] >> 1);
        let mut result = self.compute_volume(ch, 3, p4, am_offset) >> rshift;
        let clipmin = -clipmax - 1;
        if (ops >> 7) & 1 != 0 {
            result = (result + (opout[1] >> rshift)).clamp(clipmin, clipmax);
        }
        if (ops >> 8) & 1 != 0 {
            result = (result + (opout[2] >> rshift)).clamp(clipmin, clipmax);
        }
        if (ops >> 9) & 1 != 0 {
            result = (result + (opout[3] >> rshift)).clamp(clipmin, clipmax);
        }
        result
    }

    /// One ADPCM-A sample for `ch`, 12-bit signed.
    fn adpcm_a_step(&mut self, ch: usize, rom: &[u8]) -> i32 {
        // Read the channel's limits first: they live in the register file, which `c` would borrow.
        let end = (self.adpcm_end(ch) + 1) << ADPCM_ADDRESS_SHIFT;
        let c = &mut self.adpcm_a[ch];
        if !c.playing {
            c.signal = 0;
            return 0;
        }
        if !c.nibble {
            // ymfm checks the end (only the low 20 bits are compared on the YM2610) when it is about
            // to fetch the first nibble of a byte, so the last byte's low nibble still plays.
            if (c.address ^ end) & 0xF_FFFF == 0 {
                c.playing = false;
                c.signal = 0;
                return 0;
            }
            c.byte = rom.get(c.address).copied().unwrap_or(0);
            c.address = c.address.wrapping_add(1);
        }
        let data = if c.nibble { c.byte & 0x0F } else { c.byte >> 4 };
        c.nibble = !c.nibble;
        let delta = (2 * (data as i32 & 7) + 1) * ADPCM_STEPS[c.step] / 8;
        let delta = if data & 8 != 0 { -delta } else { delta };
        c.signal = (c.signal + delta) & 0xFFF;
        let step = c.step as i32 + STEP_INC[(data & 7) as usize];
        c.step = step.clamp(0, 48) as usize;
        // 12-bit accumulator, as `ymfm_adpcm` keeps it (the YM2610 wraps, like the MSM5205).
        // The output formula lives in the mixer, which also has the level registers.
        c.signal
    }

    /// Render `frames` stereo samples at 48 kHz from the currently programmed state.
    ///
    /// The 55,555 Hz -> 48 kHz conversion **carries its state across calls**: the fractional position
    /// and the previous chip sample live on the chip. That matters because the board renders audio in
    /// small chunks while the 68k runs (16 samples at a time, so a register write lands mid-frame) —
    /// restarting the interpolation at position 0 on every chunk put a discontinuity every 16 samples,
    /// i.e. ~3,000 clicks a second, and advanced the content slower than it was played. That is the
    /// "buzzing" the app made, and the CLI produced it too.
    pub fn render(&mut self, adpcm_rom: &[u8], frames: usize, out: &mut Vec<i16>) {
        let ratio = FM_RATE as f64 / crate::audio::SAMPLE_RATE as f64;
        if !self.rs_started {
            self.rs_fill(adpcm_rom);
            if self.rs_queue.is_empty() {
                return;
            }
            let first = self.rs_queue.pop_front().unwrap_or([0, 0]);
            self.rs_prev = [first[0] as i32, first[1] as i32];
            self.rs_started = true;
        }
        for _ in 0..frames {
            if self.rs_queue.is_empty() {
                self.rs_fill(adpcm_rom);
                if self.rs_queue.is_empty() {
                    break;
                }
            }
            let next = self.rs_queue[0];
            for c in 0..2 {
                let s0 = self.rs_prev[c] as f64;
                let s1 = next[c] as f64;
                out.push((s0 + (s1 - s0) * self.rs_frac) as i16);
            }
            self.rs_frac += ratio;
            while self.rs_frac >= 1.0 {
                if let Some(s) = self.rs_queue.pop_front() {
                    self.rs_prev = [s[0] as i32, s[1] as i32];
                    self.rs_frac -= 1.0;
                } else {
                    self.rs_fill(adpcm_rom);
                    if self.rs_queue.is_empty() {
                        self.rs_frac = 0.0;
                        break;
                    }
                }
            }
        }
    }

    /// Top up the resampler's chip-sample queue in blocks, so the per-sample path does not allocate.
    fn rs_fill(&mut self, adpcm_rom: &[u8]) {
        const BLOCK: usize = 128;
        let block = self.render_fm_samples(adpcm_rom, BLOCK);
        for pair in block.chunks_exact(2) {
            self.rs_queue.push_back([pair[0], pair[1]]);
        }
    }

    /// Render exactly `samples` stereo samples at the chip's own rate (`FM_RATE`).
    ///
    /// This is the reference-harness entry point: it advances the chip by exactly `samples`
    /// clocks with no 48 kHz rounding, so consecutive calls line up with ymfm's `generate(n)`
    /// call-for-call. (`render_at` is the same renderer with the *batch* converted from frames.)
    pub fn render_fm_samples(&mut self, adpcm_rom: &[u8], samples: usize) -> Vec<i16> {
        // ymfm re-caches every channel after a register write (`m_modified_channels`); do it once
        // before rendering this batch (writes happen between render calls).
        if self.fm_modified {
            for ch in 0..6 {
                self.cache_operator(ch);
            }
            self.fm_modified = false;
        }
        let mut out = Vec::with_capacity(samples * 2);
        for _ in 0..samples {
            let mut left = 0i32;
            let mut right = 0i32;
            let mut mix_ssg = 0i32;
            let mut mix_fm = 0i32;
            let mut mix_a = 0i32;
            let mut mix_b = 0i32;

            // SSG: ymfm `ssg_engine` clocked through the 2:9 resampler into output channel 2, then
            // folded to mono. `ssg_resample_step` is the exact `resample_2_9` state machine.
            let ssg = self.ssg_resample_step();
            left += ssg;
            right += ssg;
            mix_ssg += ssg;

            // Envelope clock: ymfm advances `m_env_counter`, skipping the value whose low two bits
            // are 3, so the EG runs at 1/3 of the sample rate (the divider is `EG_CLOCK_DIVIDER`).
            self.env_counter = self.env_counter.wrapping_add(1);
            if self.env_counter & 3 == 3 {
                self.env_counter = self.env_counter.wrapping_add(1);
            }
            // FM: clock every channel exactly as ymfm's `fm_engine_base::clock` +
            // `fm_channel::clock` + `fm_operator::clock`: advance the LFO, shift the operator-1 feedback
            // history, then for each operator clock the envelope (only when the EG divider fires) and
            // the phase.
            let lfo_raw_pm = self.clock_noise_and_lfo();
            for ch in 0..6 {
                self.fm[ch].fb_hist[0] = self.fm[ch].fb_hist[1];
                self.fm[ch].fb_hist[1] = self.fm[ch].fb_in;
                for op in 0..4 {
                    if self.env_counter & 3 == 0 {
                        self.clock_envelope(ch, op, self.env_counter >> 2);
                    }
                    let ps = if self.fm[ch].ops[op].pm_dynamic {
                        // PM-enabled channel: the step depends on the LFO's raw PM value this sample.
                        self.compute_phase_step(ch, op, lfo_raw_pm)
                    } else {
                        self.fm[ch].ops[op].phase_step
                    };
                    self.fm[ch].ops[op].phase = self.fm[ch].ops[op].phase.wrapping_add(ps);
                }
            }

            // FM output: `fm_engine_base::output(out, rshift = 1, clipmax = 32767)`, then pan.
            for ch in 0..6 {
                let v = self.fm_channel_out(ch, 1, 32767);
                let pan = self.fm[ch].pan;
                if pan & 0x80 != 0 {
                    left += v;
                    mix_fm += v;
                }
                if pan & 0x40 != 0 {
                    right += v;
                    mix_fm += v;
                }
            }

            // ADPCM-A: ymfm clocks it once whenever `env_counter & 3 == 0` (the same tick as the FM
            // envelope) — which, because of the env skip, is every 3rd sample, not every 4th. The
            // accumulator is *held* between clocks and output every sample.
            if self.env_counter & 3 == 0 {
                for ch in 0..6 {
                    self.adpcm_a_step(ch, adpcm_rom);
                }
            }
            {
                // ymfm `adpcm_a_channel::output`: both levels are attenuations, XORed with their
                // maximum. `vol >= 63` is silence. The 12-bit accumulator is sign-extended and scaled.
                let total = self.adpcm_total_level() as i32;
                for ch in 0..6 {
                    let acc = self.adpcm_a[ch].signal;
                    let instr = self.adpcm_level(ch) as i32;
                    let vol = (instr ^ 0x1F) + (total ^ 0x3F);
                    if vol >= 63 {
                        continue;
                    }
                    let mul = 15 - (vol & 7);
                    let shift = 5 + (vol >> 3);
                    let signed = (((acc << 4) as u16) as i16) as i32;
                    let v = ((signed * mul) >> shift) & !3;
                    let pan = self.adpcm_pan(ch);
                    if pan & 2 != 0 {
                        left += v;
                        mix_a += v;
                    }
                    if pan & 1 != 0 {
                        right += v;
                        mix_a += v;
                    }
                }
            }

            // ADPCM-B: clocked every FM sample (ymfm `clock_fm_and_adpcm`), then interpolated out.
            {
                self.adpcm_b.clock(adpcm_rom);
                // ymfm mirrors the channel's live EOS into the status word's bits 6/7; the driver
                // polls bit 7 through `$1C`/the status port before starting the next segment.
                let live = self.adpcm_b.status & AdpcmB::STATUS_EOS != 0;
                self.eos_status = (self.eos_status & 0x3F) | if live { 0xC0 } else { 0 };

                let v = self.adpcm_b.sample();
                // `KOF98_ADPCM_B_PAN=<hex>`: diagnostic. KOF '98 never writes `$11` (pan) and ymfm
                // resets it to 0, which is silence — so this says whether the streamed audio that the
                // driver is already producing would be audible with a pan.
                let pan = if self.b_pan_override != 0 {
                    self.b_pan_override
                } else {
                    self.adpcm_b.regs[0x01]
                };
                if pan & 0x80 != 0 {
                    left += v;
                    mix_b += v;
                }
                if pan & 0x40 != 0 {
                    right += v;
                    mix_b += v;
                }
            }

            self.stats.peak_ssg = self.stats.peak_ssg.max(mix_ssg.abs());
            self.stats.peak_fm = self.stats.peak_fm.max(mix_fm.abs());
            self.stats.peak_adpcm_a = self.stats.peak_adpcm_a.max(mix_a.abs());
            self.stats.peak_adpcm_b = self.stats.peak_adpcm_b.max(mix_b.abs());
            self.stats.live_ssg += (mix_ssg != 0) as u64;
            self.stats.live_fm += (mix_fm != 0) as u64;
            self.stats.live_adpcm_a += (mix_a != 0) as u64;
            self.stats.live_adpcm_b += (mix_b != 0) as u64;

            // `KOF98_AUDIO_SOLO=fm|a|b|ssg`: keep only one generator in the mix. "Which part of this
            // sound is wrong" is unanswerable from a summed WAV; one source at a time is a
            // measurement. `mix_*` already holds both channels' contributions.
            let (left, right) = match self.solo {
                Solo::All => (left, right),
                Solo::Ssg => (mix_ssg, mix_ssg),
                Solo::Fm => (mix_fm, mix_fm),
                Solo::AdpcmA => (mix_a, mix_a),
                Solo::AdpcmB => (mix_b, mix_b),
            };

            out.push(left.clamp(-32768, 32767) as i16);
            out.push(right.clamp(-32768, 32767) as i16);
            self.ticks += 1;
        }
        out
    }

    /// Render `frames` stereo samples at 48 kHz, oversampled from the chip rate.
    pub fn render_at(&mut self, adpcm_rom: &[u8], frames: usize) -> Vec<i16> {
        let samples_needed =
            (frames as f64 * FM_RATE as f64 / crate::audio::SAMPLE_RATE as f64).ceil() as usize + 2;
        self.render_fm_samples(adpcm_rom, samples_needed)
    }
}

/// ymfm `attenuation_to_volume`'s power table (`ymfm_fm.ipp`): 10-bit mantissas with the
/// implicit leading bit folded in and pre-shifted by 2, so the lookup is a shift.
const POWER_TABLE: [u16; 256] = [
    8168, 8148, 8124, 8104, 8080, 8060, 8040, 8016, 7996, 7972, 7952, 7932, 7908, 7888, 7864, 7844,
    7824, 7804, 7780, 7760, 7740, 7720, 7696, 7676, 7656, 7636, 7616, 7592, 7572, 7552, 7532, 7512,
    7492, 7472, 7452, 7432, 7412, 7392, 7372, 7352, 7332, 7312, 7292, 7272, 7252, 7232, 7212, 7192,
    7176, 7156, 7136, 7116, 7096, 7076, 7060, 7040, 7020, 7000, 6984, 6964, 6944, 6928, 6908, 6888,
    6868, 6852, 6832, 6816, 6796, 6776, 6760, 6740, 6724, 6704, 6688, 6668, 6652, 6632, 6616, 6596,
    6580, 6560, 6544, 6524, 6508, 6492, 6472, 6456, 6436, 6420, 6404, 6384, 6368, 6352, 6336, 6316,
    6300, 6284, 6264, 6248, 6232, 6216, 6200, 6180, 6164, 6148, 6132, 6116, 6100, 6080, 6064, 6048,
    6032, 6016, 6000, 5984, 5968, 5952, 5936, 5920, 5904, 5888, 5872, 5856, 5840, 5824, 5808, 5792,
    5776, 5760, 5744, 5732, 5716, 5700, 5684, 5668, 5652, 5636, 5624, 5608, 5592, 5576, 5564, 5548,
    5532, 5516, 5504, 5488, 5472, 5456, 5444, 5428, 5412, 5400, 5384, 5368, 5356, 5340, 5328, 5312,
    5296, 5284, 5268, 5256, 5240, 5228, 5212, 5200, 5184, 5168, 5156, 5144, 5128, 5116, 5100, 5088,
    5072, 5060, 5044, 5032, 5020, 5004, 4992, 4976, 4964, 4952, 4936, 4924, 4912, 4896, 4884, 4872,
    4856, 4844, 4832, 4820, 4804, 4792, 4780, 4768, 4752, 4740, 4728, 4716, 4704, 4688, 4676, 4664,
    4652, 4640, 4628, 4616, 4600, 4588, 4576, 4564, 4552, 4540, 4528, 4516, 4504, 4492, 4480, 4468,
    4456, 4444, 4432, 4420, 4408, 4396, 4384, 4372, 4360, 4348, 4336, 4324, 4312, 4300, 4288, 4276,
    4264, 4256, 4244, 4232, 4220, 4208, 4196, 4184, 4176, 4164, 4152, 4140, 4128, 4120, 4108, 4096,
];

/// ymfm `attenuation_increment`: the 4-bit attenuation step for a 6-bit rate and a 3-bit index.
const INCREMENT_TABLE: [u32; 64] = [
    0x00000000, 0x00000000, 0x10101010, 0x10101010, 0x10101010, 0x10101010, 0x11101110, 0x11101110,
    0x10101010, 0x10111010, 0x11101110, 0x11111110, 0x10101010, 0x10111010, 0x11101110, 0x11111110,
    0x10101010, 0x10111010, 0x11101110, 0x11111110, 0x10101010, 0x10111010, 0x11101110, 0x11111110,
    0x10101010, 0x10111010, 0x11101110, 0x11111110, 0x10101010, 0x10111010, 0x11101110, 0x11111110,
    0x10101010, 0x10111010, 0x11101110, 0x11111110, 0x10101010, 0x10111010, 0x11101110, 0x11111110,
    0x10101010, 0x10111010, 0x11101110, 0x11111110, 0x10101010, 0x10111010, 0x11101110, 0x11111110,
    0x11111111, 0x21112111, 0x21212121, 0x22212221, 0x22222222, 0x42224222, 0x42424242, 0x44424442,
    0x44444444, 0x84448444, 0x84848484, 0x88848884, 0x88888888, 0x88888888, 0x88888888, 0x88888888,
];

/// Given a 5.8 fixed-point attenuation, return the 13-bit linear volume (ymfm).
fn attenuation_to_volume(input: u32) -> u32 {
    POWER_TABLE[(input & 0xFF) as usize] as u32 >> (input >> 8)
}

fn attenuation_increment(rate: u32, index: u32) -> u32 {
    (INCREMENT_TABLE[(rate & 0x3F) as usize] >> (4 * (index & 7))) & 0xF
}

#[allow(dead_code)]
fn env_gain(level: i32) -> i32 {
    if level >= 1023 * 8 {
        return 0;
    }
    let db = level as f64 / 8.0; // 8 units per dB
    let g = 32767.0 * 10f64.powf(-db / 20.0);
    g as i32
}

/// ymfm `abs_sin_attenuation`: the OPN chip's 4.8 log-sine, one quarter wave (256 entries).
/// The full 1024-entry waveform mirrors this; see `sin_waveform()`.
const S_SIN_TABLE: [u16; 256] = [
    2137, 1731, 1543, 1419, 1326, 1252, 1190, 1137, 1091, 1050, 1013, 979, 949, 920, 894, 869, 846,
    825, 804, 785, 767, 749, 732, 717, 701, 687, 672, 659, 646, 633, 621, 609, 598, 587, 576, 566,
    556, 546, 536, 527, 518, 509, 501, 492, 484, 476, 468, 461, 453, 446, 439, 432, 425, 418, 411,
    405, 399, 392, 386, 380, 375, 369, 363, 358, 352, 347, 341, 336, 331, 326, 321, 316, 311, 307,
    302, 297, 293, 289, 284, 280, 276, 271, 267, 263, 259, 255, 251, 248, 244, 240, 236, 233, 229,
    226, 222, 219, 215, 212, 209, 205, 202, 199, 196, 193, 190, 187, 184, 181, 178, 175, 172, 169,
    167, 164, 161, 159, 156, 153, 151, 148, 146, 143, 141, 138, 136, 134, 131, 129, 127, 125, 122,
    120, 118, 116, 114, 112, 110, 108, 106, 104, 102, 100, 98, 96, 94, 92, 91, 89, 87, 85, 83, 82,
    80, 78, 77, 75, 74, 72, 70, 69, 67, 66, 64, 63, 62, 60, 59, 57, 56, 55, 53, 52, 51, 49, 48, 47,
    46, 45, 43, 42, 41, 40, 39, 38, 37, 36, 35, 34, 33, 32, 31, 30, 29, 28, 27, 26, 25, 24, 23, 23,
    22, 21, 20, 20, 19, 18, 17, 17, 16, 15, 15, 14, 13, 13, 12, 12, 11, 10, 10, 9, 9, 8, 8, 7, 7,
    7, 6, 6, 5, 5, 5, 4, 4, 4, 3, 3, 3, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0,
];

/// ymfm `s_detune_adjustment`, indexed by 5-bit keycode and the 3-bit detune field.
const S_DETUNE: [[i32; 4]; 32] = [
    [0, 0, 1, 2],
    [0, 0, 1, 2],
    [0, 0, 1, 2],
    [0, 0, 1, 2],
    [0, 1, 2, 2],
    [0, 1, 2, 3],
    [0, 1, 2, 3],
    [0, 1, 2, 3],
    [0, 1, 2, 4],
    [0, 1, 3, 4],
    [0, 1, 3, 4],
    [0, 1, 3, 5],
    [0, 2, 4, 5],
    [0, 2, 4, 6],
    [0, 2, 4, 6],
    [0, 2, 5, 7],
    [0, 2, 5, 8],
    [0, 3, 6, 8],
    [0, 3, 6, 9],
    [0, 3, 7, 10],
    [0, 4, 8, 11],
    [0, 4, 8, 12],
    [0, 4, 9, 13],
    [0, 5, 10, 14],
    [0, 5, 11, 16],
    [0, 6, 12, 17],
    [0, 6, 13, 19],
    [0, 7, 14, 20],
    [0, 8, 16, 22],
    [0, 8, 16, 22],
    [0, 8, 16, 22],
    [0, 8, 16, 22],
];

/// ymfm `s_algorithm_ops` (OPN algorithms 0..7), with `ALGORITHM(op2in,op3in,op4in,op1out,op2out,op3out)`.
const ALGORITHM_OPS: [u16; 8] = [
    1 | (2 << 1) | (3 << 4),                                  // 0: O1->O2->O3->O4
    0 | (5 << 1) | (3 << 4),                                  // 1: (O1+O2)->O3->O4
    0 | (2 << 1) | (6 << 4),                                  // 2: (O1+(O2->O3))->O4
    1 | (0 << 1) | (7 << 4),                                  // 3: ((O1->O2)+O3)->O4
    1 | (0 << 1) | (3 << 4) | (1 << 8),                       // 4: (O1->O2)+(O3->O4)
    1 | (1 << 1) | (1 << 4) | (1 << 8) | (1 << 9),            // 5
    1 | (0 << 1) | (0 << 4) | (1 << 8) | (1 << 9),            // 6
    0 | (0 << 1) | (0 << 4) | (1 << 7) | (1 << 8) | (1 << 9), // 7
];

#[cfg(test)]
mod tests {
    use super::*;

    fn peak(buf: &[i16]) -> u16 {
        buf.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0)
    }

    /// Write a register the way the Z80 does: `port` 0/2 = address latch, 1/3 = data.
    fn reg(ym: &mut Ym2610, port: u8, addr: u8, value: u8) {
        ym.write(port, addr);
        ym.write(port + 1, value);
    }

    #[test]
    fn a_silent_chip_renders_silence() {
        let mut ym = Ym2610::new();
        let mut out = Vec::new();
        ym.render(&[], 480, &mut out);
        assert_eq!(peak(&out), 0);
    }

    #[test]
    fn adpcm_a_key_on_plays_the_sample_rom() {
        // Channel 0: key on, start 0, end just past a few bytes, both ears at full level.
        // `$101` is the ADPCM-A *total* level and it is an attenuation: it must be written to its
        // maximum (`$3F`) or `(total ^ $3F)` keeps the whole engine silent. ymfm leaves it at 0, and
        // KOF '98 writes exactly `$101 = $3F` once, so the test has to do the same.
        let mut ym = Ym2610::new();
        reg(&mut ym, 2, 0x01, 0x3F); // total level = loudest
        reg(&mut ym, 2, 0x10, 0x00); // start low
        reg(&mut ym, 2, 0x18, 0x00); // start high
        reg(&mut ym, 2, 0x20, 0x0F); // end low
        reg(&mut ym, 2, 0x28, 0x00); // end high
                                     // The per-channel level/pan registers reset to $DF (centred, loudest), so this is a no-op
                                     // that documents the default rather than a required write.
        reg(&mut ym, 2, 0x08, 0xDF);
        reg(&mut ym, 2, 0x00, 0x01); // key on channel 0
        assert_eq!(ym.stats.adpcm_a_keyons, 1);

        // A loud alternating sample: 0x77 / 0x00 gives large positive/negative deltas.
        let rom: Vec<u8> = (0..256)
            .map(|i| if i % 2 == 0 { 0x77 } else { 0x11 })
            .collect();
        let mut out = Vec::new();
        ym.render(&rom, 480, &mut out);
        assert!(
            peak(&out) > 1000,
            "ADPCM-A should be audible, peak {}",
            peak(&out)
        );
    }

    #[test]
    fn adpcm_b_key_on_plays_the_sample_rom() {
        let mut ym = Ym2610::new();
        // ADPCM-B lives at chip addresses $10-$1B (its internal register index is the low nibble).
        reg(&mut ym, 0, 0x12, 0x00); // start low
        reg(&mut ym, 0, 0x13, 0x00); // start high
        reg(&mut ym, 0, 0x14, 0x20); // end low
        reg(&mut ym, 0, 0x15, 0x00); // end high
        reg(&mut ym, 0, 0x1B, 0xFF); // level
        reg(&mut ym, 0, 0x11, 0xC0); // pan L+R
                                     // ADPCM-B is a *resampling* decoder (ymfm `adpcm_b_channel`): `position` accumulates this
                                     // 16-bit `delta-n` and a nibble is consumed when it overflows, so `$FFFF` is ~one nibble
                                     // per sample. With `delta-n = 0` nothing is ever decoded, exactly as on the real chip.
        reg(&mut ym, 0, 0x19, 0xFF);
        reg(&mut ym, 0, 0x1A, 0xFF);
        reg(&mut ym, 0, 0x10, 0x80); // execute (key on)
        assert_eq!(ym.stats.adpcm_b_keyons, 1);

        let rom: Vec<u8> = (0..256)
            .map(|i| if i % 2 == 0 { 0x77 } else { 0x11 })
            .collect();
        let mut out = Vec::new();
        ym.render(&rom, 480, &mut out);
        assert!(
            peak(&out) > 100,
            "ADPCM-B should be audible, peak {}",
            peak(&out)
        );
    }

    #[test]
    fn adpcm_b_start_register_counts_256_byte_units() {
        // Start register 1 must read the sample ROM from offset 256, not offset 2: ymfm builds the
        // ADPCM-B engine with address_shift = 8. Decoding with `<< 1` would land at 2 (silence here).
        let mut ym = Ym2610::new();
        reg(&mut ym, 0, 0x12, 0x01); // start = 1 -> offset 256
        reg(&mut ym, 0, 0x13, 0x00);
        reg(&mut ym, 0, 0x14, 0x40); // end = 0x40 -> bound 0x4100
        reg(&mut ym, 0, 0x15, 0x00);
        reg(&mut ym, 0, 0x1B, 0xFF); // level
        reg(&mut ym, 0, 0x11, 0xC0); // pan L+R
        reg(&mut ym, 0, 0x19, 0xFF); // delta-n ~ one nibble per sample (see the sound test above)
        reg(&mut ym, 0, 0x1A, 0xFF);
        reg(&mut ym, 0, 0x10, 0x80); // execute

        let mut rom = vec![0u8; 0x5000];
        for i in 0x100..0x300 {
            rom[i] = if i % 2 == 0 { 0x77 } else { 0x11 };
        }
        let mut out = Vec::new();
        ym.render(&rom, 480, &mut out);
        assert!(
            peak(&out) > 100,
            "ADPCM-B must read start<<8, peak {}",
            peak(&out)
        );
    }

    #[test]
    fn adpcm_a_start_register_counts_256_byte_units() {
        let mut ym = Ym2610::new();
        reg(&mut ym, 2, 0x01, 0x3F); // total level = loudest (see the test above)
        reg(&mut ym, 2, 0x10, 0x01); // start low = 1 -> offset 256
        reg(&mut ym, 2, 0x18, 0x00);
        reg(&mut ym, 2, 0x20, 0x40); // end low = 0x40 -> bound 0x4100
        reg(&mut ym, 2, 0x28, 0x00);
        reg(&mut ym, 2, 0x08, 0xDF); // pan L+R, instrument level 0x1F
        reg(&mut ym, 2, 0x00, 0x01); // key on channel 0

        let mut rom = vec![0u8; 0x5000];
        for i in 0x100..0x300 {
            rom[i] = if i % 2 == 0 { 0x77 } else { 0x11 };
        }
        let mut out = Vec::new();
        ym.render(&rom, 480, &mut out);
        assert!(
            peak(&out) > 1000,
            "ADPCM-A must read start<<8, peak {}",
            peak(&out)
        );
    }

    #[test]
    fn fm_key_on_sounds() {
        let mut ym = Ym2610::new();
        // Channel 0's four operators: the register stride is `base + op*4 + ch`, so channel 0 uses
        // $30/$34/$38/$3C, $40/$44/$48/$4C, ... (`+1` addresses belong to channel 1).
        for op in 0..4usize {
            let o = (op * 4) as u8;
            reg(&mut ym, 0, 0x30 + o, 0x01); // DT=0, MULTI=1
            reg(&mut ym, 0, 0x40 + o, 0x00); // TL = loudest
            reg(&mut ym, 0, 0x50 + o, 0x1F); // AR = fastest
            reg(&mut ym, 0, 0x60 + o, 0x00); // DR
            reg(&mut ym, 0, 0x70 + o, 0x00); // SR
            reg(&mut ym, 0, 0x80 + o, 0x0F); // SL=0, RR=15
        }
        // `$A4` first: the `$A0-$AF` frequency registers are written as latched pairs, so the high
        // byte is only applied when the low byte lands (see `fm_frequency_registers_latch_as_pairs`).
        reg(&mut ym, 0, 0xA4, 0x14); // block 5, F-Num high (block 0 would be ~16 Hz)
        reg(&mut ym, 0, 0xA0, 0x69); // F-Num low
        reg(&mut ym, 0, 0xB4, 0xC0); // pan L+R
        reg(&mut ym, 0, 0xB0, 0x07); // algorithm 7 (key on is *not* here on this chip)
                                     // `$28`: bits 0-1 = channel, bit 2 = bank, bits 4-7 = operator mask (ymfm's decode).
        reg(&mut ym, 0, 0x28, 0xF0); // all four operators of channel 1
        assert_eq!(ym.stats.fm_keyons, 1, "the $28 key-on register must count");
        // Bit 2 selects the second bank: channel 4, same operator mask.
        reg(&mut ym, 0, 0x28, 0xF4);
        assert_eq!(ym.stats.fm_keyons, 2);
        // Mask 0 is a key-off and must not count as a key-on.
        reg(&mut ym, 0, 0x28, 0x00);
        assert_eq!(ym.stats.fm_keyons, 2, "key-off must not count as a key-on");

        let mut out = Vec::new();
        ym.render(&[], 4800, &mut out);
        assert!(
            peak(&out) > 100,
            "FM should be audible, peak {}",
            peak(&out)
        );
    }

    #[test]
    fn fm_pitch_matches_the_opn_formula() {
        // One cycle is 2^20 phase units (ymfm `fm_operator::phase()` returns `m_phase >> 10`), so a
        // note's frequency is `fnum * 2^(block-1) * multiple * 55555.6 / 2^20`. The old formula left
        // an extra x36 on that, which transposed every note up three and a half octaves — the
        // "radar" sound. A 1 kHz note must measure ~1 kHz.
        let mut ym = Ym2610::new();
        // All four operators need MULTI=1: a 0 in `$30/$34/$38/$3C` means x0.5, and one operator at
        // half rate makes the sum sound an octave down.
        for o in [0x30u8, 0x34, 0x38, 0x3C] {
            reg(&mut ym, 0, o, 0x01);
        }
        reg(&mut ym, 0, 0x40, 0x00);
        reg(&mut ym, 0, 0x50, 0x1F);
        reg(&mut ym, 0, 0x60, 0x00);
        reg(&mut ym, 0, 0x70, 0x00);
        reg(&mut ym, 0, 0x80, 0x0F);
        // fnum = 0x269 (617), block = 6: 617 * 2^5 / 2^20 * 55555.6 = 1046 Hz. Under ymfm's
        // `block_freq = (($A4 & 0x3f) << 8) | $A0`, `$A4` bits 0-2 are fnum bits 8-10 and bits 3-5
        // are the block, so block 6 + fnum hi 2 is `$A4 = (6 << 3) | 2 = 0x32`.
        reg(&mut ym, 0, 0xA4, 0x32);
        reg(&mut ym, 0, 0xA0, 0x69);
        reg(&mut ym, 0, 0xB0, 0x07);
        reg(&mut ym, 0, 0xB4, 0xC0);
        reg(&mut ym, 0, 0x28, 0xF0);
        let mut out = Vec::new();
        ym.render(&[], 9600, &mut out); // 0.2 s at 48 kHz
        let left: Vec<i32> = out.chunks_exact(2).map(|p| p[0] as i32).collect();
        // Skip the attack transient, then count zero crossings to estimate the fundamental.
        let body = &left[2000..];
        let zc = body.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        let hz = zc as f64 / 2.0 / (body.len() as f64 / 48_000.0);
        eprintln!("render() -> {hz:.0} Hz");
        // The chip's own rate, without the 55.5k -> 48k resampler.
        let mut ym2 = Ym2610::new();
        for o in [0x30u8, 0x34, 0x38, 0x3C] {
            reg(&mut ym2, 0, o, 0x01);
        }
        reg(&mut ym2, 0, 0x40, 0x00);
        reg(&mut ym2, 0, 0x50, 0x1F);
        reg(&mut ym2, 0, 0x60, 0x00);
        reg(&mut ym2, 0, 0x70, 0x00);
        reg(&mut ym2, 0, 0x80, 0x0F);
        reg(&mut ym2, 0, 0xA4, 0x32);
        reg(&mut ym2, 0, 0xA0, 0x69);
        reg(&mut ym2, 0, 0xB0, 0x07);
        reg(&mut ym2, 0, 0xB4, 0xC0);
        reg(&mut ym2, 0, 0x28, 0xF0);
        let chip = ym2.render_at(&[], 9600);
        let cl: Vec<i32> = chip.chunks_exact(2).map(|p| p[0] as i32).collect();
        let cbody = &cl[2500..];
        let czc = cbody
            .windows(2)
            .filter(|w| (w[0] < 0) != (w[1] < 0))
            .count();
        let chz = czc as f64 / 2.0 / (cbody.len() as f64 / (CLOCK as f64 / 144.0));
        eprintln!("render_at() -> {chz:.0} Hz");
        assert!(
            (600.0..1600.0).contains(&hz),
            "expected a ~1 kHz tone, render() measured {hz:.0} Hz, render_at() {chz:.0} Hz"
        );
    }

    #[test]
    fn fm_frequency_registers_latch_as_pairs() {
        // `$A0-$AF` are latched pairs on the OPN (ymfm `opn_registers_base::write`): an upper-half
        // write only latches, and the pair is applied when the lower half lands. A driver that
        // writes `$A0` after `$A4` therefore keeps the old block. Verified against ymfm: the same
        // register bytes produce the same output whichever order the driver uses.
        let mut ym = Ym2610::new();
        for op in 0..4usize {
            let o = (op * 4) as u8;
            reg(&mut ym, 0, 0x30 + o, 0x01);
            reg(&mut ym, 0, 0x40 + o, 0x00);
            reg(&mut ym, 0, 0x50 + o, 0x1F);
        }
        reg(&mut ym, 0, 0xB0, 0x07); // algorithm 7
        reg(&mut ym, 0, 0xB4, 0xC0); // pan L+R

        // Upper half first: it is only latched, so nothing changes yet.
        reg(&mut ym, 0, 0xA4, 0x14); // block 5
        assert_eq!(
            ym.reg_values(0, &[0xA4])[0],
            0x00,
            "$A4 must not land on its own"
        );
        assert_eq!(ym.reg_values(0, &[0xA0])[0], 0x00);

        // Writing the low half applies both bytes.
        reg(&mut ym, 0, 0xA0, 0x69);
        assert_eq!(ym.reg_values(0, &[0xA0])[0], 0x69);
        assert_eq!(
            ym.reg_values(0, &[0xA4])[0],
            0x14,
            "the latched upper half is applied with the lower half"
        );

        // The reverse order latches `$A4` without applying it: the applied block stays at 5 from
        // the pair above, and a fresh `$A0` picks the new latch up.
        reg(&mut ym, 0, 0xA4, 0x08); // block 1 in the latch
        assert_eq!(
            ym.reg_values(0, &[0xA4])[0],
            0x14,
            "still the previously applied value"
        );
        reg(&mut ym, 0, 0xA0, 0x20);
        assert_eq!(ym.reg_values(0, &[0xA0])[0], 0x20);
        assert_eq!(ym.reg_values(0, &[0xA4])[0], 0x08);
    }

    #[test]
    fn ssg_tone_sounds() {
        let mut ym = Ym2610::new();
        reg(&mut ym, 0, 0x00, 0x10); // tone period low
        reg(&mut ym, 0, 0x01, 0x00); // tone period high
        reg(&mut ym, 0, 0x08, 0x0F); // channel A volume
                                     // `$07` is the mixer: its bits are *disable* flags, so `$38` leaves the three tone channels
                                     // on and the three noise channels off (ymfm: `(noise_disable | noise_state) &
                                     // (tone_disable | tone_state)`). Leaving it at 0 enables noise too and the AND gate stays low.
        reg(&mut ym, 0, 0x07, 0x38);
        let mut out = Vec::new();
        ym.render(&[], 480, &mut out);
        assert!(
            peak(&out) > 100,
            "SSG should be audible, peak {}",
            peak(&out)
        );
    }
}
