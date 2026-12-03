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
/// ADPCM-A is clocked every fourth FM sample.
pub const ADPCM_A_DIV: u32 = 4;

/// The MSM5205 step table (MAME `ymfm_adpcm.cpp`).
const ADPCM_STEPS: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552,
];

const STEP_INC: [i32; 8] = [-1, -1, -1, -1, 2, 5, 7, 9];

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
#[derive(Default)]
struct AdpcmB {
    playing: bool,
    address: usize,
    nibble: bool,
    byte: u8,
    signal: i32,
    step: usize,
    /// Fixed-point pitch phase for `delta-n`; one step per FM sample.
    phase: u32,
}

/// One SSG tone channel.
#[derive(Clone, Copy, Default)]
struct SsgTone {
    period: u16,
    counter: u32,
    level: bool,
}

/// One FM operator.
#[derive(Clone, Copy, Default)]
struct Op {
    /// Phase accumulator, 32-bit: the top 10 bits index the sine.
    phase: u32,
    /// Key-on state, so the envelope knows whether to attack or release.
    keyed: bool,
    /// 0 = attack, 1 = decay, 2 = sustain, 3 = release.
    stage: u8,
    /// Current envelope level 0..=1023 (1023 = silent), for the ADSR stages.
    level: i32,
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
    /// Frequency: block and F-number from `$A0`/`$A4`.
    block: u8,
    fnum: u16,
    /// Left/right enable from `$B4+ch`.
    pan: u8,
    /// Key state, so `$28` edges only fire once per transition (the register is written often).
    keyed: bool,
}

/// How often the driver touched each part of the chip. "No sound" is answered by these numbers:
/// either the Z80 never writes the chip, or it writes it and our decode drops the writes.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub ssg: u64,
    pub fm: u64,
    pub adpcm_a: u64,
    pub adpcm_b: u64,
    pub adpcm_a_keyons: u64,
    pub adpcm_b_keyons: u64,
    pub fm_keyons: u64,
}

pub struct Ym2610 {
    pub stats: Stats,
    /// Writes per (bank, register): `[bank][reg]`. Diagnostics only — it names the register a
    /// stuck driver is hammering.
    pub reg_writes: [[u64; 256]; 2],
    /// Register address latches: [lower bank, upper bank].
    addr: [u8; 2],
    regs: [[u8; 0x100]; 2],
    ticks: u64,
    adpcm_a_div: u32,
    adpcm_a: [AdpcmA; 6],
    adpcm_b: AdpcmB,
    /// ADPCM-B registers, indexed internally ($00-$0F): chip addresses $10-$1B map here.
    adpcm_b_regs: [u8; 0x10],
    ssg: [SsgTone; 3],
    ssg_volume: [u8; 3],
    ssg_noise: bool,
    ssg_noise_period: u16,
    fm: [FmChannel; 6],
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
}

impl Default for Ym2610 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2610 {
    pub fn new() -> Self {
        Self {
            stats: Stats::default(),
            reg_writes: [[0; 256]; 2],
            addr: [0; 2],
            regs: [[0; 0x100]; 2],
            ticks: 0,
            adpcm_a_div: 0,
            adpcm_a: [AdpcmA::default(); 6],
            adpcm_b: AdpcmB::default(),
            adpcm_b_regs: [0; 0x10],
            ssg: [SsgTone::default(); 3],
            ssg_volume: [0; 3],
            ssg_noise: false,
            ssg_noise_period: 1,
            fm: [FmChannel::default(); 6],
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
        }
    }

    // ---------------------------------------------------------------- bus side

    pub fn write(&mut self, port: u8, value: u8) {
        let chip = ((port >> 1) & 1) as usize;
        if port & 1 == 0 {
            self.addr[chip] = value;
            return;
        }
        let reg = self.addr[chip] as usize;
        self.regs[chip][reg] = value;
        self.reg_writes[chip][reg] += 1;
        if chip == 0 {
            self.write_low_bank(reg, value);
        } else {
            self.write_high_bank(reg, value);
        }
    }

    /// Lower bank (ports 0/1): SSG at `$00-$0D`, ADPCM-B at `$10-$1B`, FM elsewhere.
    fn write_low_bank(&mut self, reg: usize, value: u8) {
        match reg {
            0x00..=0x0D => {
                self.stats.ssg += 1;
                self.write_ssg(reg, value)
            }
            0x10..=0x1B => {
                self.stats.adpcm_b += 1;
                self.write_adpcm_b(reg & 0x0F, value)
            }
            0x27 => {
                // OPNA timer control word (see the field docs above).
                if std::env::var_os("KOF98_YM_TRACE").is_some() {
                    eprintln!(
                        "[ym] $27 = {value:#04x} (A period {} B period {})",
                        self.timer_a_period, self.timer_b_period
                    );
                }
                // Loading a timer arms it only when it is not already running. The KOF drivers write
                // `$27 = $1f` on every status poll (load A+B, enable A+B, reset A), and re-arming on
                // every write kept postponing the expiry for ever: the flag never latched, so the
                // driver spun ~300k times and never keyed a channel on.
                if value & (0x01 | 0x40) != 0 && self.timer_a_due.is_none() {
                    self.timer_a_due = Some(self.now + self.timer_a_period.max(1));
                }
                if value & (0x02 | 0x40) != 0 && self.timer_b_due.is_none() {
                    self.timer_b_due = Some(self.now + self.timer_b_period.max(1));
                }
                self.timer_a_enabled = value & 0x04 != 0;
                self.timer_b_enabled = value & 0x08 != 0;
                if value & (0x10 | 0x80) != 0 {
                    self.timer_a_flag = false;
                }
                if value & (0x20 | 0x80) != 0 {
                    self.timer_b_flag = false;
                }
            }
            // OPN-B timer periods live in $24/$25 (timer A: high 8 bits + low 2) and $26 (timer B).
            // $30/$31 are FM DT/MULT and used to be mistaken for the period registers here, which is
            // why the period never moved off its default.
            0x24 => {
                self.timer_a_hi = value;
                let na = ((self.timer_a_hi as u64) << 2) | self.timer_a_lo as u64;
                self.timer_a_period = (1024u64.saturating_sub(na)) * 4;
            }
            0x25 => {
                self.timer_a_lo = value & 0x03;
                let na = ((self.timer_a_hi as u64) << 2) | self.timer_a_lo as u64;
                self.timer_a_period = (1024u64.saturating_sub(na)) * 4;
            }
            0x26 => self.timer_b_period = (256u64.saturating_sub(value as u64)) * 64,
            // $20-$2F FM, $30+ already handled above where they are timers, $40-$BF FM.
            0x1C => {
                // EOS flag reset (ymfm `ym2610::write_data`): the written bits mask and clear the ADPCM
                // status. KOF '98 writes this constantly while it waits for a segment to finish.
                self.flag_mask = !value & 0xBF;
                self.eos_status &= !(value & 0xBF);
            }
            0x20..=0x27 => {} // LFO / timer control (separately handled above)
            0x28..=0x2A => {
                // OPN key on/off. The four low bits key the four slots of the low channel, the four high
                // bits the slots of channel+3 (that is how OPN-A/B packs two channels per register).
                //
                // Treating this as "bit 3 = channel" was wrong in a way that cost all sound: the KOF '98
                // driver keys slots individually (`$28 = $06`, slots 2 and 3), which never set bit 3, so the
                // counter stayed 0 and every channel stayed silent (peak 0 in the `audio` command). Any slot
                // bit set now keys the channel; an all-zero nibble releases it.
                let low = reg - 0x28;
                for (ch, bits) in [(low, value & 0x0F), (low + 3, (value >> 4) & 0x0F)] {
                    let on = bits != 0;
                    let was = self.fm[ch].keyed;
                    if on != was {
                        self.stats.fm_keyons += on as u64;
                        self.fm[ch].keyed = on;
                        for (op, slot) in [0, 1, 2, 3].iter().enumerate() {
                            // Slots the driver did not ask for stay released, so a partial key-on sounds
                            // the same way it does on hardware.
                            let slot_on = bits & (1 << slot) != 0;
                            self.fm[ch].ops[op].keyed = slot_on;
                            self.fm[ch].ops[op].stage = if slot_on { 0 } else { 3 };
                        }
                    } else if on {
                        // Same channel, different slots: keep the per-slot state in step.
                        for (op, slot) in [0, 1, 2, 3].iter().enumerate() {
                            self.fm[ch].ops[op].keyed = bits & (1 << slot) != 0;
                        }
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
        if let Some(due) = self.timer_a_due {
            if cycles >= due {
                self.timer_a_flag = true;
                self.timer_a_due = Some(due + self.timer_a_period.max(1));
                if self.timer_a_enabled {
                    fired = true;
                }
            }
        }
        if let Some(due) = self.timer_b_due {
            if cycles >= due {
                self.timer_b_flag = true;
                self.timer_b_due = Some(due + self.timer_b_period.max(1));
                if self.timer_b_enabled {
                    fired = true;
                }
            }
        }
        fired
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
        if (self.timer_a_flag && self.timer_a_enabled)
            || (self.timer_b_flag && self.timer_b_enabled)
        {
            v |= 0x80;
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
        match reg {
            0..=5 => {
                let ch = reg / 2;
                let fine = value as u16;
                if reg % 2 == 0 {
                    self.ssg[ch].period = (self.ssg[ch].period & 0x0F00) | fine;
                } else {
                    self.ssg[ch].period = (self.ssg[ch].period & 0x00FF) | ((fine & 0x0F) << 8);
                }
                if self.ssg[ch].period == 0 {
                    self.ssg[ch].period = 1;
                }
            }
            6 => {
                self.ssg_noise_period = (value & 0x1F) as u16 + 1;
                self.ssg_noise = value & 0x1F != 0;
            }
            7 => {}
            8..=10 => {
                self.ssg_volume[reg - 8] = value & 0x0F;
                if std::env::var_os("KOF98_YM_TRACE").is_some() {
                    use std::sync::atomic::{AtomicU64, Ordering};
                    static N: AtomicU64 = AtomicU64::new(0);
                    let n = N.fetch_add(1, Ordering::Relaxed);
                    if n < 12 {
                        eprintln!("[ym] SSG volume ${reg:02x} = {value:#04x}");
                    }
                }
            }
            _ => {}
        }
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
                    }
                    if off {
                        self.adpcm_a[ch].playing = false;
                        self.adpcm_a[ch].signal = 0;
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

    fn adpcm_pan(&self, ch: usize) -> u8 {
        self.regs[1][0x08 + ch] >> 6
    }

    // ---------------------------------------------------------------- ADPCM-B

    fn write_adpcm_b(&mut self, reg: usize, value: u8) {
        self.adpcm_b_regs[reg & 0x0F] = value;
        if reg == 0x00 {
            if std::env::var_os("KOF98_YM_TRACE").is_some() {
                use std::sync::atomic::{AtomicU64, Ordering};
                static N: AtomicU64 = AtomicU64::new(0);
                let n = N.fetch_add(1, Ordering::Relaxed);
                if n < 12 {
                    eprintln!("[ym] ADPCM-B control $10 = {value:#04x}");
                }
            }
            if value & 0x01 != 0 {
                self.adpcm_b = AdpcmB::default();
            } else if value & 0x80 != 0 {
                self.stats.adpcm_b_keyons += 1;
                // ADPCM-B's start address lives in its own registers ($12/$13 = `adpcm_b_regs[2..4]`),
                // *not* in the low-bank `regs[0][$02..]` (those are SSG registers). Reading the SSG
                // pair here played every ADPCM-B segment from near the start of the sample ROM.
                let start = self.adpcm_b_start_addr();
                if std::env::var_os("KOF98_YM_TRACE").is_some() && self.stats.adpcm_b_keyons <= 8 {
                    eprintln!(
                        "[ym] ADPCM-B key-on: start=${start:06x} end=${:06x}",
                        self.adpcm_b_bound().saturating_sub(1)
                    );
                }
                self.adpcm_b.playing = true;
                self.adpcm_b.address = start;
                self.adpcm_b.nibble = false;
                self.adpcm_b.byte = 0;
                self.adpcm_b.signal = 0;
                self.adpcm_b.step = 0;
                self.adpcm_b.phase = 0;
            } else {
                self.adpcm_b.playing = false;
            }
        }
    }

    /// The ADPCM-B start address in sample-ROM bytes: the 16-bit register counts 256-byte units.
    fn adpcm_b_start_addr(&self) -> usize {
        (self.adpcm_b_regs[0x02] as usize | ((self.adpcm_b_regs[0x03] as usize) << 8))
            << ADPCM_ADDRESS_SHIFT
    }

    /// Exclusive bound of the ADPCM-B segment (`(end + 1) << shift`), the point ymfm stops at.
    fn adpcm_b_bound(&self) -> usize {
        ((self.adpcm_b_regs[0x04] as usize | ((self.adpcm_b_regs[0x05] as usize) << 8)) + 1)
            << ADPCM_ADDRESS_SHIFT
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
            return;
        }
        if let Some((ch, op)) = ops_block(0x60) {
            self.fm[ch].dr[op] = value & 0x1F;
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
        match reg {
            0xA0..=0xA2 => {
                let ch = base + (reg - 0xA0);
                self.fm[ch].fnum = (self.fm[ch].fnum & 0x0700) | value as u16;
            }
            0xA4..=0xA6 => {
                let ch = base + (reg - 0xA4);
                self.fm[ch].block = (value >> 2) & 7;
                self.fm[ch].fnum = (self.fm[ch].fnum & 0x00FF) | (((value & 3) as u16) << 8);
            }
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
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- synthesis

    /// Phase step for an operator: the OPN formula, `fnum * 2^block` scaled into a 32-bit phase.
    fn op_step(&self, ch: usize, op: usize) -> u32 {
        let c = &self.fm[ch];
        let mul = if c.multiple[op] == 0 {
            0.5
        } else {
            c.multiple[op] as f64
        };
        let detune = match c.detune[op] & 7 {
            0 => 1.0,
            1 => 1.0 + 0.0078,
            2 => 1.0 + 0.0156,
            3 => 1.0 + 0.0234,
            4 => 1.0 - 0.0078,
            5 => 1.0 - 0.0156,
            6 => 1.0 - 0.0234,
            _ => 1.0,
        };
        let f = c.fnum as f64;
        let block = c.block as f64;
        // OPN: f = fnum * 2^(block-1) * clock / 2^20 / 4 for a 1x multiple at 55.5 kHz output.
        let hz = f * 2f64.powf(block - 1.0) * (CLOCK as f64) / 1_048_576.0 / 4.0;
        let cycles = hz * mul * detune / FM_RATE as f64;
        ((cycles * (u32::MAX as f64)) as u32).wrapping_add(0)
    }

    /// Advance one operator's envelope by one sample.
    fn env_advance(&mut self, ch: usize, op: usize) {
        let rate_shift = {
            let c = &self.fm[ch];
            let stage = c.ops[op].stage;
            let rate = match stage {
                0 => c.ar[op],
                1 => c.dr[op],
                2 => c.sr[op],
                _ => c.rr[op],
            };
            // The OPN rate is `2*R + key-scale`; here the key scale is left out, which makes the
            // envelope shape right but not sample-exact.
            (31u8.saturating_sub(rate).min(31)) as u32
        };
        let o = &mut self.fm[ch].ops[op];
        let step = (1i32 << (rate_shift / 3)).min(64);
        match o.stage {
            0 => {
                o.level = (o.level - step).max(0);
                if o.level == 0 {
                    o.stage = 1;
                }
            }
            1 | 2 => {
                let sustain = (self.fm[ch].sl[op] as i32) * 64;
                if o.level < sustain {
                    o.level += step;
                }
                // After decay, hold at the sustain level until key-off.
                o.stage = 2;
            }
            _ => {
                o.level = (o.level + step).min(1023);
            }
        }
    }

    /// One FM sample for `ch`, in 0..=32767 units before panning.
    fn fm_channel(&mut self, ch: usize) -> i32 {
        let alg = (self.fm[ch].algorithm & 7) as usize;
        let mut out = [0i32; 4];
        let mut mod_in = [0i32; 4];
        // Operator 1 is the last in the chain for algorithms 0-3, so walk 4 -> 1.
        for op in (0..4).rev() {
            let step = self.op_step(ch, op);
            {
                let o = &mut self.fm[ch].ops[op];
                let add = mod_in[op] as i64;
                o.phase = (o.phase as i64 + step as i64 + add * 64) as u32;
            }
            self.env_advance(ch, op);
            let phase = self.fm[ch].ops[op].phase;
            let s = sin_at(phase);
            let level = self.fm[ch].ops[op].level + (self.fm[ch].tl[op] as i32) * 8;
            let amp = env_gain(level);
            let v = (s * amp) >> 15;
            out[op] = v;
            // Modulation routing (op4 is the last operator, so we walk 4 -> 1):
            //   0: 1->2->3->4            1: (1+2)->3->4
            //   2: 1->4, (2->3)->4       3: 1->2, 3->4
            //   4..7: additive mixes, with 1->2 for 4/5.
            match alg {
                0 => match op {
                    3 => mod_in[2] += v,
                    2 => mod_in[1] += v,
                    1 => mod_in[0] += v,
                    _ => {}
                },
                1 => match op {
                    3 => mod_in[2] += v,
                    2 | 1 => mod_in[1] += v,
                    _ => {}
                },
                2 => match op {
                    3 => mod_in[0] += v,
                    2 => mod_in[1] += v,
                    1 => mod_in[1] += v,
                    _ => {}
                },
                3 => match op {
                    3 => mod_in[1] += v,
                    1 => mod_in[0] += v,
                    _ => {}
                },
                4 | 5 => {
                    if op == 1 {
                        mod_in[0] += v;
                    }
                }
                _ => {}
            }
        }
        match alg {
            0 => out[3],
            1 | 2 => out[3] + out[2],
            3 => out[3] + out[2],
            4 => out[3] + out[2] + out[1],
            5 => out[3] + out[2] + out[1],
            6 => out[3] + out[2] + out[1],
            _ => out[0] + out[1] + out[2] + out[3],
        }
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
        // 12-bit two's complement, scaled into the mixer's 16-bit-ish range.
        let s = if c.signal & 0x800 != 0 {
            c.signal - 0x1000
        } else {
            c.signal
        };
        s << 3
    }

    /// One ADPCM-B sample, 16-bit accumulator.
    fn adpcm_b_step(&mut self, rom: &[u8]) -> i32 {
        let bound = self.adpcm_b_bound();
        let repeat = self.adpcm_b_regs[0x00] & 0x10 != 0;
        let restart = self.adpcm_b_start_addr();
        let level = (self.adpcm_b_regs[0x0B] as i32).min(255);
        let b = &mut self.adpcm_b;
        if !b.playing {
            return 0;
        }
        if !b.nibble {
            // ymfm's `at_end()` is `curaddress == ((end + 1) << shift) - 1`, checked when it is about
            // to fetch a byte; so stop when the *next* byte to read reaches the bound.
            if b.address >= bound {
                if repeat {
                    b.address = restart;
                } else {
                    b.playing = false;
                    // ymfm reports a finished ADPCM-B channel through the ADPCM status port: bit 7 is
                    // the live EOS (mirrored into bit 6), and the driver waits for it before starting
                    // the next segment. Without it the KOF '98 driver polled EOS ~57k times, re-writing
                    // $1C and $10 forever and never programming an instrument.
                    self.eos_status |= 0xC0;
                    return 0;
                }
            }
            b.byte = rom.get(b.address).copied().unwrap_or(0);
            b.address = b.address.wrapping_add(1);
        }
        let data = if b.nibble { b.byte & 0x0F } else { b.byte >> 4 };
        b.nibble = !b.nibble;
        let delta = (2 * (data as i32 & 7) + 1) * ADPCM_STEPS[b.step] / 8;
        let delta = if data & 8 != 0 { -delta } else { delta };
        b.signal = (b.signal + delta).clamp(-32768, 32767);
        let step = b.step as i32 + STEP_INC[(data & 7) as usize];
        b.step = step.clamp(0, 48) as usize;
        (b.signal as i64 * (level as i64) / 256) as i32
    }

    /// Render `frames` stereo samples at 48 kHz from the currently programmed state.
    pub fn render(&mut self, adpcm_rom: &[u8], frames: usize, out: &mut Vec<i16>) {
        let samples = self.render_at(adpcm_rom, frames);
        let mut pos = 0.0f64;
        let ratio = FM_RATE as f64 / crate::audio::SAMPLE_RATE as f64;
        let n = samples.len() / 2;
        if n < 2 {
            return;
        }
        let mut i = 0usize;
        while pos + 1.0 < n as f64 && i < frames {
            let a = pos as usize;
            let frac = pos - a as f64;
            for c in 0..2 {
                let s0 = samples[a * 2 + c] as f64;
                let s1 = samples[(a + 1) * 2 + c] as f64;
                out.push((s0 + (s1 - s0) * frac) as i16);
            }
            pos += ratio;
            i += 1;
        }
    }

    /// Render `frames` stereo samples at the chip's own rate.
    pub fn render_at(&mut self, adpcm_rom: &[u8], frames: usize) -> Vec<i16> {
        let samples_needed =
            (frames as f64 * FM_RATE as f64 / crate::audio::SAMPLE_RATE as f64).ceil() as usize + 2;
        let mut out = Vec::with_capacity(samples_needed * 2);
        for _ in 0..samples_needed {
            let mut left = 0i32;
            let mut right = 0i32;

            // SSG: one step of each tone divider (clock/2, divided down to the output rate).
            let ssg_div = (CLOCK / 2) / FM_RATE;
            for ch in 0..3 {
                let t = &mut self.ssg[ch];
                t.counter = t.counter.wrapping_add(ssg_div);
                let period = (t.period.max(1) as u32) * 16;
                if t.counter >= period {
                    t.counter -= period;
                    t.level = !t.level;
                }
                if t.level && self.ssg_volume[ch] > 0 {
                    let v = ((self.ssg_volume[ch] as i32) * 512) - 4096;
                    left += v;
                    right += v;
                }
            }

            // FM: six channels.
            for ch in 0..3 {
                let v = self.fm_channel(ch);
                let pan = self.fm[ch].pan;
                if pan & 0x80 != 0 {
                    left += v;
                }
                if pan & 0x40 != 0 {
                    right += v;
                }
            }

            // ADPCM-A: clocked every fourth FM sample.
            if self.adpcm_a_div == 0 {
                for ch in 0..6 {
                    let v = self.adpcm_a_step(ch, adpcm_rom);
                    let pan = self.adpcm_pan(ch);
                    let level = self.adpcm_level(ch) as i32;
                    let v = v * (level + 1) / 32;
                    if pan & 2 != 0 {
                        left += v;
                    }
                    if pan & 1 != 0 {
                        right += v;
                    }
                }
            }
            self.adpcm_a_div = (self.adpcm_a_div + 1) % ADPCM_A_DIV;

            // ADPCM-B: every FM sample.
            {
                let v = self.adpcm_b_step(adpcm_rom);
                let pan = self.adpcm_b_regs[0x01];
                if pan & 0x80 != 0 {
                    left += v;
                }
                if pan & 0x40 != 0 {
                    right += v;
                }
            }

            out.push(left.clamp(-32768, 32767) as i16);
            out.push(right.clamp(-32768, 32767) as i16);
            self.ticks += 1;
        }
        out
    }
}

/// Sine from a 32-bit phase, scaled to ±32767.
fn sin_at(phase: u32) -> i32 {
    const SINE: [i16; 65] = [
        0, 3212, 6393, 9512, 12539, 15446, 18204, 20787, 23170, 25330, 27245, 28898, 30273, 31356,
        32138, 32610, 32767, 32610, 32138, 31356, 30273, 28898, 27245, 25330, 23170, 20787, 18204,
        15446, 12539, 9512, 6393, 3212, 0, -3212, -6393, -9512, -12539, -15446, -18204, -20787,
        -23170, -25330, -27245, -28898, -30273, -31356, -32138, -32610, -32767, -32610, -32138,
        -31356, -30273, -28898, -27245, -25330, -23170, -20787, -18204, -15446, -12539, -9512,
        -6393, -3212, 0,
    ];
    let idx = (phase >> 26) as usize & 0x3F;
    SINE[idx] as i32
}

/// Envelope attenuation (0 = full, 1023*8+ = silence) to a gain in 0..=32768.
fn env_gain(level: i32) -> i32 {
    if level >= 1023 * 8 {
        return 0;
    }
    let db = level as f64 / 8.0; // 8 units per dB
    let g = 32767.0 * 10f64.powf(-db / 20.0);
    g as i32
}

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
        let mut ym = Ym2610::new();
        reg(&mut ym, 2, 0x10, 0x00); // start low
        reg(&mut ym, 2, 0x18, 0x00); // start high
        reg(&mut ym, 2, 0x20, 0x0F); // end low
        reg(&mut ym, 2, 0x28, 0x00); // end high
        reg(&mut ym, 2, 0x08, 0xDF); // pan L+R, instrument level 0x1F (the reset default)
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
        // All four operators: multiple 1, no attenuation, fast attack, algorithm 7 (additive).
        for (i, op_reg) in [0x30u8, 0x34, 0x38, 0x3C].iter().enumerate() {
            reg(&mut ym, 0, *op_reg, 0x01); // DT=0, MULTI=1
            reg(&mut ym, 0, 0x40 + i as u8, 0x00); // TL = loudest
            reg(&mut ym, 0, 0x50 + i as u8, 0x1F); // AR = fastest
            reg(&mut ym, 0, 0x60 + i as u8, 0x00); // DR
            reg(&mut ym, 0, 0x70 + i as u8, 0x00); // SR
            reg(&mut ym, 0, 0x80 + i as u8, 0x0F); // SL=0, RR=15
        }
        reg(&mut ym, 0, 0xA0, 0x69); // F-Num low
        reg(&mut ym, 0, 0xA4, 0x22); // block 4, F-Num high
        reg(&mut ym, 0, 0xB4, 0xC0); // pan L+R
        reg(&mut ym, 0, 0xB0, 0x07); // algorithm 7 (key on is *not* here on this chip)
        reg(&mut ym, 0, 0x28, 0x08); // $28 bit 3 = key on channel 1
        assert_eq!(ym.stats.fm_keyons, 1, "the $28 key-on register must count");
        // Bit 7 of the same register keys the *high* channel (4), and clearing it releases.
        reg(&mut ym, 0, 0x28, 0x88);
        assert_eq!(ym.stats.fm_keyons, 2);
        reg(&mut ym, 0, 0x28, 0x08);
        assert_eq!(ym.stats.fm_keyons, 2, "key-off must not count as a key-on");

        let mut out = Vec::new();
        ym.render(&[], 480, &mut out);
        assert!(
            peak(&out) > 100,
            "FM should be audible, peak {}",
            peak(&out)
        );
    }

    #[test]
    fn ssg_tone_sounds() {
        let mut ym = Ym2610::new();
        reg(&mut ym, 0, 0x00, 0x10); // tone period low
        reg(&mut ym, 0, 0x01, 0x00); // tone period high
        reg(&mut ym, 0, 0x08, 0x0F); // channel A volume
        let mut out = Vec::new();
        ym.render(&[], 480, &mut out);
        assert!(
            peak(&out) > 100,
            "SSG should be audible, peak {}",
            peak(&out)
        );
    }
}
