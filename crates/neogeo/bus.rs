//! The MVS board: memory map, palettes, the LSPC video registers and the Z80 sound link.
//!
//! The 68000 sees a 16 MiB space that the cartridge and the board decode into windows. Only the
//! parts KOF '98 actually touches are modelled; anything else answers zero (reads) or is dropped
//! (writes) so a stray access cannot panic the program.
//!
//! VRAM is 64 Ki words and its layout is the one the LSPC expects:
//!
//! | words            | contents                                  |
//! |------------------|-------------------------------------------|
//! | 0x0000..0x1FFF   | SCB1: sprite Y/size table                  |
//! | 0x2000..0x3FFF   | SCB2: sprite tile + palette                |
//! | 0x4000..0x5FFF   | SCB3: sprite X + size link                 |
//! | 0x6000..0x7FFF   | SCB4: sprite zoom                          |
//! | 0x8000..0x87FF   | FIX: the 40x32 text plane                  |
//!
//! (Those five base addresses are the only ones a reader needs to change if a variant board
//! disagrees; they are named constants below.)

use crate::cpu::{Bus, PcHistory};
use crate::video::Lspc;

pub const WORK_RAM_SIZE: usize = 64 * 1024;
pub const PALETTE_WORDS: usize = 16 * 1024; // 256 palettes x 16 entries
pub const VRAM_WORDS: usize = 64 * 1024;

/// One MVS frame at 12 MHz / 59.19 Hz (NTSC): 202,780 68k clocks, 264 lines (`NEOGEO_VTOTAL`).
/// Used both for the vertical counter read at `$3C0006` and as the frame budget the runners use.
pub const FRAME_CYCLES: u64 = 202_780;
pub const FRAME_LINES: u64 = 264;

/// 68k clocks between watchdog kicks before the board resets.
///
/// MAME: `WATCHDOG_TIMER(config, "watchdog").set_time(attotime::from_ticks(3244030,
/// NEOGEO_MASTER_CLOCK))` — 3,244,030 master (24 MHz) clocks, i.e. 1,622,015 68k clocks, about
/// 0.135 s. Games use it as a protection check: they initialise the backup RAM, then sit in a
/// delay loop and *expect* the board to reset; if it does not, they run on and mark the check
/// failed (KOF '97 then shows the "original SNK boards only" warning and halts).
pub const WATCHDOG_CLOCKS: u64 = 1_622_015;

pub const VRAM_SCB1: u16 = 0x0000;
pub const VRAM_SCB2: u16 = 0x2000;
pub const VRAM_SCB3: u16 = 0x4000;
pub const VRAM_SCB4: u16 = 0x6000;
/// The FIX (text) plane lives at $7000 in VRAM and is stored **column-major**: each of the 40
/// columns owns 32 consecutive words, one per row (`neogeorecomp/src/video.c:244`).
pub const VRAM_FIX: u16 = 0x7000;

/// Cartridge program ROM, split the way the board decodes it.
pub struct Cart {
    pub program: Vec<u8>,
    /// Size of the fixed bank (`P1`); the banked window starts here.
    pub p1_size: usize,
}

/// The board. `Mvs` owns the cartridge EPROMs' addressable parts plus the RAMs.
pub struct Mvs {
    pub cart: Cart,
    pub work_ram: Vec<u8>,
    /// 16-bit palette entries in the board's own 0x0GBR format.
    pub palette: Vec<u16>,
    pub vram: Vec<u16>,
    pub lspc: Lspc,
    /// Cartridge bank selector (`$2FFFF0` on the MVS).
    pub bank: u32,
    /// Controller ports: P1 and P2, one bit per direction/button.
    pub p1: u16,
    pub p2: u16,
    /// Structured pad state used by the status registers (start/select/coin), so a scripted input
    /// can actually press them; `p1`/`p2` carry the direction/button bits.
    pub pads1: Pad,
    pub pads2: Pad,
    /// Sound CPU link: command to the Z80 and its reply.
    pub sound_command: u16,
    pub sound_reply: u16,
    /// The board's byte-wide latch for the 68000's odd-address writes.
    pub vram_addr: u32,
    pub vram_mod: u32,
    pub lspc_mode: u16,
    pub hscroll: u16,
    pub vscroll: u16,
    /// The MVS system ROM (BIOS), 64 KiB..128 KiB, mapped at `$C00000`. Empty when the user has not
    /// supplied one: the board then runs nothing, which the app reports instead of showing black.
    pub bios: Vec<u8>,
    /// The BIOS fix ROM (`sfix`), used for text when the cartridge's S ROM is banked. Optional.
    pub bios_fix: Vec<u8>,
    /// `000-lo.lo`, the sprite vertical-zoom table. Passed to the renderer; empty means "no zoom".
    pub l0: Vec<u8>,
    /// Sprite **auto-animation**: the hardware increments a 3-bit (or 2-bit) counter once every
    /// `anim_speed + 1` frames and substitutes it into the tile code of sprites whose attribute
    /// word opts in (bit 3 → 3 bits, bit 2 → 2 bits). MAME's `auto_animation_timer_callback` does
    /// exactly this once per frame, at VSSTART.
    pub anim_counter: u8,
    pub anim_speed: u8,
    /// Frames left before the next increment (MAME `m_auto_animation_frame_counter`).
    pub anim_frame_counter: u8,
    /// Video-control bit 3: the game can switch the whole feature off.
    pub anim_disabled: bool,
    /// How many VRAM words have been written into each 0x100-word block (diagnostics: it shows
    /// which sprite structures the game actually builds).
    pub vram_write_blocks: [u32; 0x88],
    /// Test switch (active low in the status register) and the backup-RAM lock.
    pub test_switch: bool,
    pub backup_locked: bool,
    /// Backup (memory-card) RAM at $D00000, 64 KiB.
    pub backup: Vec<u8>,
    /// Which half of palette RAM $400000 addresses; the system latch's PALBANK bit picks it.
    pub palette_bank: usize,
    /// Whether page 0 shows the BIOS vectors (1) or the cartridge's own (0): SWPBIOS/SWPROM.
    pub bios_vectors: bool,
    /// Whether the FIX layer should read the BIOS text ROM instead of the cartridge's.
    pub fix_from_bios: bool,
    /// 68k cycles since reset: the calendar's and the watchdog's time base.
    pub cycles: u64,
    /// When the watchdog resets the board, in 68k cycles. Kicked by writes to `$300001`.
    pub watchdog_deadline: u64,
    /// How many watchdog resets the board has taken: the diagnostics report it.
    pub watchdog_resets: u64,
    /// The Z80 sound board, with the cartridge's `M1` program banked into it.
    pub sound: crate::sound::Sound,
    /// The uPD4990A real-time clock, bit-banged through the I/O ports.
    pub rtc: Rtc,
    /// How many times the program read the cartridge's fixed bank and banked window, and the last
    /// bank value selected. Cheap instrumentation: it answers "did the BIOS even look at the cart?".
    pub cart_fixed_reads: u64,
    /// The last few cartridge addresses the program read: shows whether it ever looked at the
    /// header's entry points ($122/$128/$12E/$134).
    pub cart_read_log: Vec<u32>,
    /// How many command bytes the 68000 sent to the sound CPU, and how many times it read the reply.
    pub sound_commands: u64,
    pub sound_reply_reads: u64,
    /// Every 68k write into the sound window, by address: a command written to an address the model
    /// ignores would otherwise look like "the 68k never talks to the sound board".
    pub sound_writes: Vec<(u32, u8)>,
    pub sound_status_reads: u64,
    pub sound_reply_values: Vec<u32>,
    pub sound_status_values: Vec<u32>,
    /// The bytes the program wrote to the calendar port ($380051): the bit order of the data, clock
    /// and strobe lines can be read straight off this sequence.
    pub rtc_writes: Vec<u8>,
    pub cart_banked_reads: u64,
    pub last_bank_write: u16,
    /// Whether KOF '98's cartridge protection latch is present (the encrypted cart). When it is,
    /// writing $0090 or $00F0 to $20AAAA makes the "NEO-GEO" header at $100 read back a handshake
    /// word instead — the anti-bootleg overlay MAME models in `prot_kof98.cpp`.
    pub protection: bool,
    /// 0 = no handshake requested, 1 after a $0090 write, 2 after $00F0.
    pub prot_state: u8,
    /// How many times the cartridge protection latch was written (`$20aaaa`). Diagnostic: the
    /// encrypted KOF '98 program probes it, the decrypted repack does not.
    pub prot_writes: u64,
    /// Level-held interrupt state, MAME `neogeo.cpp`: VBlank (IRQ1), display-position (IRQ2) and the
    /// power-on IRQ3. A pending flag stays set until the 68k writes `$3C000C` to acknowledge it, so an
    /// interrupt raised while the mask blocks delivery is not lost.
    pub vblank_pending: bool,
    pub raster_pending: bool,
    pub irq3_pending: bool,
    /// `$3C0006` bits 4-7: IRQ2 enable / load-relative / autoload-vblank / autoload-repeat.
    pub display_control: u16,
    /// Display-position counter (`$3C0008`/`$3C000A`), in pixel clocks.
    pub display_counter: u32,
    /// When the display-position IRQ is due, in 68k cycles, and its reload delta.
    raster_due: Option<u64>,
    raster_delta: u64,
    /// The address the CPU will fetch its next instruction from (updated on every opcode/operand
    /// fetch). Write-only and unmapped reads answer with the word there — the 68000 open bus —
    /// exactly as MAME's `unmapped_r` (`space.read_word(m_maincpu->pc())`).
    cpu_pc: u32,
    /// Last stack pointer the CPU reported (diagnostics: the command probe reads the caller).
    cpu_sp: u32,
    /// The last eight fetch addresses, newest last. A single PC cannot say whether the CPU jumped into
    /// empty cartridge space or was mid-instruction; a short history can.
    pc_hist: PcHistory,
    /// Guards `open_bus` against a read that itself lands on an open-bus address.
    open_bus_recurse: bool,
    /// The first address the program touched that this board model does not provide (the system
    /// ROM is the usual one). `None` while every access landed in modelled memory.
    pub unmapped: Option<u32>,
    /// Set once, when the sprite-Y blanking write fires (see `lspc_write`); the CLI dumps the CPU
    /// registers at that moment so the copy's source pointer can be read.
    pub blank_hit: Option<u32>,
    /// Optional forensic watch: log (once) the PC that writes a zero into this work-RAM address.
    /// Set from `KOF98_WATCH_RAM=<hex>`; answers "who zeroed the sprite source".
    pub watch_ram: Option<u32>,
    /// Optional forensic watch: log every *change* of this work-RAM byte with the writing PC and
    /// cycle. Set from `KOF98_WATCH_CHANGE=<hex>`; answers "who turns the layer off / on".
    pub watch_change: Option<u32>,
    /// Bits compared by `KOF98_WATCH_CHANGE` (`KOF98_WATCH_MASK=<hex>`, default `0xff`). The sprite
    /// upload only uses `byte & 3`, so mask `03` ignores the per-frame bit-7 toggle.
    watch_mask: u8,
    /// Only start the `KOF98_WATCH_CHANGE` log at this cycle (`KOF98_WATCH_FROM=<n>`, default 0).
    watch_from: u64,
    watch_last: Option<u8>,
    watch_count: u32,
}

impl Mvs {
    pub fn new(program: Vec<u8>) -> Self {
        Self::with_p1_size(program, 0x100000)
    }

    /// Build the board with the cartridge's own fixed-bank size (1 MiB on KOF '97, 2 MiB on some
    /// KOF '98 dumps).
    pub fn with_p1_size(program: Vec<u8>, p1_size: usize) -> Self {
        Self {
            cart: Cart { program, p1_size },
            work_ram: vec![0; WORK_RAM_SIZE],
            palette: vec![0; PALETTE_WORDS],
            vram: vec![0; VRAM_WORDS],
            lspc: Lspc::new(),
            bank: 0,
            p1: 0xFFFF,
            p2: 0xFFFF,
            pads1: Pad::default(),
            pads2: Pad::default(),
            sound_command: 0,
            sound_reply: 0,
            vram_addr: 0,
            vram_mod: 1,
            lspc_mode: 0,
            hscroll: 0,
            vscroll: 0,
            bios: Vec::new(),
            bios_fix: Vec::new(),
            l0: Vec::new(),
            anim_counter: 0,
            anim_speed: 0,
            anim_frame_counter: 0,
            anim_disabled: false,
            vram_write_blocks: [0; 0x88],
            test_switch: false,
            backup_locked: true,
            // Backup (NVRAM) RAM powers up zero-filled, as MAME's zero-initialised `saveram` does. It
            // used to be $FF, which made the BIOS/game's `TST.w $D00100` take a "card present" branch
            // and deadlock. Battery-backed SRAM on a real board is random, but a cold start is what the
            // boot path expects to see.
            backup: vec![0x00; 0x10000],
            palette_bank: 0,
            bios_vectors: true,
            fix_from_bios: true,
            cycles: 0,
            watchdog_deadline: WATCHDOG_CLOCKS,
            watchdog_resets: 0,
            sound: crate::sound::Sound::new(Vec::new()),
            rtc: Rtc::new(),
            cart_fixed_reads: 0,
            cart_read_log: Vec::new(),
            sound_commands: 0,
            sound_reply_reads: 0,
            sound_writes: Vec::new(),
            sound_status_reads: 0,
            sound_reply_values: Vec::new(),
            sound_status_values: Vec::new(),
            rtc_writes: Vec::new(),
            cart_banked_reads: 0,
            last_bank_write: 0,
            protection: false,
            prot_writes: 0,
            prot_state: 0,
            vblank_pending: false,
            raster_pending: false,
            irq3_pending: false,
            display_control: 0,
            display_counter: 0,
            raster_due: None,
            raster_delta: 0,
            cpu_pc: 0,
            cpu_sp: 0,
            pc_hist: PcHistory::new(),
            open_bus_recurse: false,
            unmapped: None,
            blank_hit: None,
            // `KOF98_WATCH_RAM=<hex>` (absolute work-RAM address) switches on the one-shot forensic.
            watch_ram: std::env::var("KOF98_WATCH_RAM").ok().and_then(|s| {
                u32::from_str_radix(
                    s.trim().trim_start_matches("0x").trim_start_matches('$'),
                    16,
                )
                .ok()
            }),
            watch_change: std::env::var("KOF98_WATCH_CHANGE").ok().and_then(|s| {
                u32::from_str_radix(
                    s.trim().trim_start_matches("0x").trim_start_matches('$'),
                    16,
                )
                .ok()
            }),
            watch_last: None,
            watch_count: 0,
            watch_mask: std::env::var("KOF98_WATCH_MASK")
                .ok()
                .and_then(|s| u8::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
                .unwrap_or(0xFF),
            watch_from: std::env::var("KOF98_WATCH_FROM")
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0),
        }
    }

    /// The MVS system latch at `$3A0000`: the address selects the function and carries the bit.
    /// `(addr >> 1) & 7` = 1 SWPBIOS/SWPROM, 5 BRDFIX, 6 SRAMLOCK/UNLOCK, 7 PALBANK; the value is
    /// address bit 4, exactly as MAME's `hc259_device::write_a3` decodes it (the 68k's byte lane
    /// is the latch's D input, so the written data byte is not used).
    fn system_latch(&mut self, addr: u32, _value: u16) {
        let bit = (addr >> 4) & 1 == 1;
        let sel = (addr >> 1) & 7;
        if std::env::var_os("KOF98_LATCH_TRACE").is_some() {
            eprintln!(
                "[latch] f{} addr=${addr:06x} sel={sel} bit={bit}",
                self.cycles / crate::bus::FRAME_CYCLES
            );
        }
        match sel {
            1 => self.bios_vectors = !bit,
            5 => {
                // One latch bit selects both the board SFIX and the board sound ROM; 0 = BIOS.
                self.fix_from_bios = !bit;
                self.sound.set_use_bios_sound(!bit);
            }
            6 => self.backup_locked = !bit,
            7 => self.palette_bank = if bit { 1 } else { 0 },
            _ => {}
        }
    }

    /// `$320001`: coins, service and the calendar's two handshake bits (base $3F).
    fn status_a(&self) -> u16 {
        // Bits 6 and 7 are the calendar's time-pulse and data-out lines. They must actually move,
        // because the BIOS shifts the time out of them bit by bit. Bits 0..2 are the coins/service
        // lines, active low, so a scripted press clears them.
        0x3F & !(if self.pads1.coin { 0x01 } else { 0 } | if self.pads2.coin { 0x02 } else { 0 })
            | if self.rtc.tp(self.cycles) { 0x40 } else { 0 }
            | if self.rtc.data_out(self.cycles) {
                0x80
            } else {
                0
            }
    }

    /// `$380001`: start/select buttons and the MVS/AES select bit (base $7F).
    fn status_b(&self) -> u16 {
        // Bit 7 = 1 tells the BIOS this is an MVS board (a coin-op), which is what the cartridge
        // images in this project are. Without it the BIOS takes an AES path and never calls the
        // cartridge's entry points. Bits 0..3 are start/select for the two players, active low.
        let mut v = 0x7F;
        if self.pads1.start {
            v &= !0x01;
        }
        if self.pads1.select {
            v &= !0x02;
        }
        if self.pads2.start {
            v &= !0x04;
        }
        if self.pads2.select {
            v &= !0x08;
        }
        v | 0x80
    }

    /// Set player 1 from the raw port word the presenters send (active low: bit set = released).
    ///
    /// `p1` alone is only the direction/button word (`$300000`/`$340000`); **coin, start and select live in
    /// `$320001`/`$380001`**, which read `pads1`. Before this, `pads1` was filled only by the CLI's input
    /// script, so in both apps the board saw `pads1.coin == false` forever: pressing coin (2) or start (3)
    /// did nothing at all. Decode the same mask into `pads1` so both paths agree.
    pub fn set_p1_bits(&mut self, bits: u16) {
        self.p1 = bits;
        let on = |mask: u16| bits & mask == 0; // active low: cleared bit = pressed
        self.pads1 = Pad {
            up: on(0x0001),
            down: on(0x0002),
            left: on(0x0004),
            right: on(0x0008),
            a: on(0x0010),
            b: on(0x0020),
            c: on(0x0040),
            d: on(0x0080),
            start: on(0x0100),
            coin: on(0x0200),
            plus: on(0x0400),
            minus: on(0x0800),
            select: on(0x1000),
        };
    }

    /// Give the board both sound programs: the cartridge's `M1` and the BIOS's `sm1.sm1` (the one
    /// the Z80 runs at power-on; the boot code switches to the cartridge's later).
    pub fn set_sound_roms(&mut self, m1: Vec<u8>, sm1: Vec<u8>, samples: Vec<u8>) {
        self.sound = crate::sound::Sound::new(m1);
        self.sound.set_bios_sound(sm1);
        self.sound.set_samples(samples);
    }

    /// Give the board its system ROM. `sfix` is the BIOS fix ROM (optional).
    pub fn set_bios(&mut self, bios: Vec<u8>, sfix: Vec<u8>) {
        self.bios = bios;
        self.bios_fix = sfix;
        self.unmapped = None;
    }

    /// Give the board the `000-lo.lo` sprite vertical-zoom table.
    pub fn set_l0(&mut self, l0: Vec<u8>) {
        self.l0 = l0;
    }

    /// Render `frames` of stereo audio at 48 kHz from the sound board's current register state.
    ///
    /// The YM2610 is register-driven, so this must be called while the Z80 keeps writing it; the
    /// `audio` command does exactly that, frame by frame.
    pub fn render_audio(&mut self, set: &crate::roms::RomSet, frames: usize) -> Vec<i16> {
        // `KOF98_AUDIO_CHIP_RATE=1`: hand back the chip's own 55,555 Hz samples instead of the 48 kHz
        // resample. Diagnostic: it separates noise that is in the synthesis from noise the linear
        // resampler adds (it has no anti-alias filter).
        if std::env::var_os("KOF98_AUDIO_CHIP_RATE").is_some() {
            let chip = (frames as f64 * crate::ym2610::FM_RATE as f64
                / crate::audio::SAMPLE_RATE as f64)
                .ceil() as usize
                + 2;
            return self.sound.ym.render_at(&set.samples, chip);
        }
        let mut out = Vec::with_capacity(frames * 2);
        self.sound.ym.render(&set.samples, frames, &mut out);
        out
    }

    /// Build the board from a loaded cartridge, carrying its fixed-bank split and, for the
    /// encrypted KOF '98 set, the cartridge protection latch.
    /// Assert the VBlank interrupt line (level). The CLI calls this once per frame; the line stays
    /// asserted until the program acknowledges it at `$3C000C` (bit 2), exactly as MAME does.
    pub fn raise_vblank(&mut self) {
        self.vblank_pending = true;
        // The auto-animation counter advances once per frame (MAME ties it to VSSTART).
        self.tick_animation();
        // AUTOLOAD_VBLANK (bit 6 of the IRQ2 control byte): re-arm the display-position IRQ each frame.
        if self.display_control & 0x0040 != 0 && self.raster_delta != 0 {
            self.raster_due = Some(self.cycles.wrapping_add(self.raster_delta));
        }
    }

    /// One frame's worth of the sprite auto-animation: MAME
    /// `auto_animation_timer_callback` — hold `speed` frames, then bump the counter.
    pub fn tick_animation(&mut self) {
        if self.anim_frame_counter == 0 {
            self.anim_frame_counter = self.anim_speed;
            self.anim_counter = self.anim_counter.wrapping_add(1);
        } else {
            self.anim_frame_counter -= 1;
        }
    }

    /// Highest asserted interrupt level, or `None`. MAME drives IRQ3 (power-on), IRQ2 (display
    /// position) and IRQ1 (VBlank) as separate level lines; the 68k serves the highest.
    pub fn pending_irq(&self) -> Option<u8> {
        if self.irq3_pending {
            Some(3)
        } else if self.raster_pending {
            Some(2)
        } else if self.vblank_pending {
            Some(1)
        } else {
            None
        }
    }

    /// `$3C000C`: bit 0 clears IRQ3, bit 1 the display-position IRQ, bit 2 VBlank.
    fn ack_interrupt(&mut self, data: u16) {
        if data & 0x1 != 0 {
            self.irq3_pending = false;
        }
        if data & 0x2 != 0 {
            self.raster_pending = false;
        }
        if data & 0x4 != 0 {
            self.vblank_pending = false;
        }
    }

    /// Called once per 68k step: fire the display-position IRQ when its cycle arrives.
    pub fn tick_irq(&mut self) {
        if let Some(due) = self.raster_due {
            if self.cycles >= due {
                if self.display_control & 0x0010 != 0 {
                    self.raster_pending = true;
                }
                self.raster_due = if self.display_control & 0x0080 != 0 && self.raster_delta != 0 {
                    Some(self.cycles.wrapping_add(self.raster_delta))
                } else {
                    None
                };
            }
        }
    }

    /// `$3C0008`/`$3C000A`: the display-position counter, in pixel clocks. With LOAD_RELATIVE set the
    /// IRQ is scheduled `(counter + 1)` pixels from now — 2 68k cycles per pixel (12 MHz vs 6 MHz).
    fn set_display_counter(&mut self, msb: bool, value: u16) {
        if msb {
            self.display_counter = (self.display_counter & 0x0000_FFFF) | ((value as u32) << 16);
        } else {
            self.display_counter = (self.display_counter & 0xFFFF_0000) | value as u32;
            if self.display_control & 0x0020 != 0 {
                self.raster_delta = (self.display_counter as u64 + 1) * 2;
                self.raster_due = Some(self.cycles.wrapping_add(self.raster_delta));
            }
        }
    }

    pub fn from_set(set: &crate::roms::RomSet) -> Self {
        let mut mvs = Self::with_p1_size(set.program.clone(), set.p1_size);
        mvs.protection = set.protection;
        mvs
    }

    /// `$2FFFF0`: the low three bits pick a 1 MiB window inside the banked image. As on the real
    /// board, a selector past the last available bank wraps to bank 0 (MAME's `write_banksel`
    /// resets any bank whose window would start past the end of the image).
    pub fn set_bank(&mut self, value: u16) {
        let banks = self.cart.program.len() / 0x100000; // fixed bank + banked MiBs
        let mut bank = (value & 7) as usize;
        if banks <= 1 || bank + 1 >= banks {
            bank = 0;
        }
        self.bank = bank as u32;
        self.last_bank_write = value;
    }

    /// The value a read of unmapped / write-only space returns: the word at the CPU's next-fetch
    /// address (MAME: `unmapped_r`). The recurse guard mirrors MAME's `m_recurse` and stops a read
    /// that lands on another open-bus address from looping.
    fn open_bus(&mut self) -> u16 {
        if self.open_bus_recurse {
            return 0xFFFF;
        }
        self.open_bus_recurse = true;
        let word = self.read16(self.cpu_pc);
        self.open_bus_recurse = false;
        word
    }

    /// Addresses the board does not decode, or decodes write-only. Those answer with `open_bus`
    /// rather than a constant, because the BIOS reads one of them (`$300001`, the watchdog port) to
    /// steer its boot path — see `$C11B70`.
    fn is_open_bus(addr: u32) -> bool {
        matches!(
            addr,
            0x360000..=0x37FFFF | 0x3A0000..=0x3A1FFF | 0x3E0000..=0x3FFFFF | 0x800000..=0x800FFF
        ) || (addr & 1 == 1 && (0x300000..=0x31FFFF).contains(&addr) && addr & 0x80 == 0)
    }
    fn protection_write(&mut self, value: u16) {
        self.prot_writes += 1;
        match value {
            0x0090 => self.prot_state = 1,
            0x00F0 => self.prot_state = 2,
            _ => {}
        }
    }

    /// The header word the latch returns while a handshake is active, or `None` to read the ROM.
    /// `$100` is the first word, `$102` the second (`prot_kof98.cpp: protection_r`).
    fn protection_read(&self, addr: u32) -> Option<u16> {
        let first = addr == 0x000100;
        match self.prot_state {
            1 => Some(if first { 0x00C2 } else { 0x00FD }),
            2 => Some(if first { 0x4E45 } else { 0x4F2D }),
            _ => None,
        }
    }

    fn program_byte(&self, addr: u32) -> u8 {
        // 0x000000..0x0FFFFF is the fixed 1 MiB, 0x200000..0x2FFFFF is the banked window.
        if addr < 0x100000 {
            *self.cart.program.get(addr as usize).unwrap_or(&0)
        } else {
            let offset = self.cart.p1_size as u32 + self.bank * 0x100000 + (addr - 0x200000);
            *self.cart.program.get(offset as usize).unwrap_or(&0)
        }
    }

    /// The last eight addresses the 68000 fetched from, oldest first. Every 16-bit fetch is pushed
    /// (operand words included), so this is a short trace of where the current instruction came
    /// from — enough to tell "entered this loop at its top" from "jumped into the middle".
    /// Allocates, so call it only when a diagnostic is actually reporting.
    pub fn pc_history(&self) -> Vec<u32> {
        self.pc_hist.to_vec()
    }
}

impl Bus for Mvs {
    fn set_cpu_sp(&mut self, sp: u32) {
        self.cpu_sp = sp;
    }

    fn set_cpu_pc(&mut self, pc: u32) {
        self.cpu_pc = pc & 0x00FF_FFFF;
        self.pc_hist.push(self.cpu_pc);
    }

    fn read8(&mut self, addr: u32) -> u8 {
        let a = addr & 0x00FF_FFFF;
        // The single-slot MVS reads the DIP switches as one byte at $300001. All switches off is
        // $FF, which keeps "Setting Mode" off — without this the BIOS sometimes saw Setting Mode =
        // On (from the open bus) and entered its SETUP menu instead of booting the cartridge.
        if a == 0x300001 {
            return 0xFF;
        }
        // The controller port is an 8-bit byte at the EVEN address (reference io.c `io_read8`:
        // `$300000` even -> `~p1`, joystick + A/B/C/D, active low). The generic big-endian byte split
        // at the bottom returned the HIGH byte of the 16-bit pad word (start/coin), so every
        // direction/button read the game made was garbage and menus (e.g. character select) could not
        // be navigated. `$300001`/`$340001` stay DIPs/`$FF` (above).
        if a == 0x300000 {
            return (self.p1 & 0xFF) as u8;
        }
        if a == 0x340000 {
            return (self.p2 & 0xFF) as u8;
        }
        // A byte read of an open-bus address answers from the open bus, not from the aligned word's
        // other lane (the `$300001` watchdog read is exactly this).
        if Self::is_open_bus(a) {
            let w = self.open_bus();
            return if a & 1 != 0 { w as u8 } else { (w >> 8) as u8 };
        }
        let word = self.read16(addr & !1);
        if addr & 1 != 0 {
            word as u8
        } else {
            (word >> 8) as u8
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        // The 68000's bus is 24 bits wide: bits 31..24 are not decoded by the board, so $C0000204
        // and $00C00204 are the same byte on hardware. Without this mask every access through a
        // 32-bit address (the reset vector, for one) missed its decode window entirely.
        let addr = addr & 0x00FF_FFFF;
        match addr {
            0x000000..=0x0FFFFF | 0x200000..=0x2FFFFF => {
                if addr < 0x100000 {
                    self.cart_fixed_reads += 1;
                } else {
                    self.cart_banked_reads += 1;
                }
                if self.cart_read_log.len() < 64 {
                    self.cart_read_log.push(addr);
                }
                let a = addr & !1;
                // The protection latch answers the header handshake, and MAME installs it on the
                // **four bytes `$00100-$00103` only** (`space.install_read_handler(0x00100, 0x00103,
                // protection_r)`), so once the game has put it in state 1 or 2 every *other* cartridge
                // read must still come from the ROM. Consulting it across the whole ROM range made
                // `protection_read` return `$4e45`/`$4f2d` for every address (its `offset` argument
                // only distinguishes `$100` from "anything else"), which destroyed execution and left
                // KOF '98 halting on `illegal instruction 0x4f2d` — with the board answering `$4f2d`
                // for every ROM address, exactly as the diagnostic showed.
                if self.protection && (0x000100..=0x000103).contains(&addr) {
                    if let Some(w) = self.protection_read(a) {
                        return w;
                    }
                }
                // Page 0 shows the BIOS vector table on top of the cartridge: the 68000 resets
                // through those eight vectors, and they are the system ROM's, not the cart's.
                if a < 0x80 && self.bios_vectors && !self.bios.is_empty() {
                    let off = a as usize;
                    if off + 1 < self.bios.len() {
                        return ((self.bios[off] as u16) << 8) | self.bios[off + 1] as u16;
                    }
                }
                ((self.program_byte(a) as u16) << 8) | self.program_byte(a + 1) as u16
            }
            // Work RAM is 64 KiB and MAME mirrors it across $100000-$1FFFFF (`mirror(0x0f0000)`).
            // The cart uses high mirrors ($1159C2), so decoding only $100000-$10FFFF stopped it.
            0x100000..=0x1FFFFF => {
                let i = (addr - 0x100000) as usize & (WORK_RAM_SIZE - 1);
                ((self.work_ram[i] as u16) << 8) | self.work_ram[i + 1] as u16
            }
            // I/O block. The values matter: the BIOS decides what kind of board it is on from
            // these bits, and reads the coin/service/test inputs and the calendar through them.
            0x300000..=0x31FFFF => {
                if addr & 1 == 0 {
                    self.p1 // player 1, active low
                } else if addr & 0x80 != 0 {
                    0x3F | if self.test_switch { 0 } else { 0x80 } // 1-slot board status
                } else {
                    // No DIPs at this address: it is open bus (MAME maps nothing here for reads).
                    self.open_bus()
                }
            }
            0x320000..=0x33FFFF => {
                // One 16-bit register with two byte lanes: the high byte ($320000) is the sound
                // driver's reply, the low byte ($320001) is the status word (coins, service and the
                // calendar's two lines). Returning only one of them made the BIOS's
                // `MOVE.b $320001` read the reply's low byte — always zero — so it waited for the
                // calendar's time-pulse bit for ever and never sent a command.
                if addr & 1 == 0 {
                    self.sound_reply_reads += 1;
                } else {
                    self.sound_status_reads += 1;
                }
                ((self.sound.reply() as u16) << 8) | (self.status_a() & 0xFF)
            }
            // Palette RAM is decoded at $400000-$7FFFFF on the MVS; $3A0000 is the system latch and
            // is write-only. (Having the palette at $3A0000 made the BIOS's SRAMLOCK write land in
            // colour memory, which is why it never recognised the cartridge.)
            0x3A0000..=0x3A1FFF => self.open_bus(), // the system latch is write-only
            0x400000..=0x7FFFFF => {
                let i =
                    (((addr - 0x400000) / 2) as usize + self.palette_bank * 0x1000) % PALETTE_WORDS;
                self.palette[i]
            }
            // The MVS I/O block. The BIOS and the games read and write these windows constantly;
            // modelling them as readable zeros with writable sinks lets the boot proceed and makes
            // the next blocker visible instead of stopping on the first register touch.
            0x340000..=0x35FFFF => {
                if addr & 1 == 0 {
                    self.p2
                } else {
                    0xFF
                }
            }
            0x360000..=0x37FFFF => self.open_bus(),
            0x380000..=0x39FFFF => {
                // status_b is the HIGH byte of the SYSTEM port (MAME: `PORT_BIT(0x8000, ...)` for the
                // MVS bit, `0x7000` for the memory-card sense), so a byte read at the even address
                // must see it. Putting it in the low byte made `MOVE.b $380000` read 0x00 and sent
                // the BIOS down its "memory card present" path. The unused low byte reads 0xFF.
                if addr & 1 == 0 {
                    (((self.status_b() & 0xFF) as u16) << 8) | 0x00FF
                } else {
                    0xFF
                }
            }
            // MAME mirrors the LSPC window across the whole $3C0000-$3DFFFF block
            // (`map(0x3c0000, 0x3c0007).mirror(0x01fff8)`), so a read anywhere in it is a video
            // register read, never "unmapped": KOF '98 reads $3C6704 during its boot and this
            // model used to stop the board there. Offsets the LSPC does not implement read as 0.
            0x3C0000..=0x3DFFFF => self.lspc_read(addr & 0x0FFF),
            0x3E0000..=0x3FFFFF => self.open_bus(),
            0x800000..=0x800FFF => self.open_bus(),
            // The system ROM: supplied by the user (this project ships none). MAME mirrors the
            // 128 KiB block every 128 KiB across $C00000-$CFFFFF (`mirror(0x0e0000)`), and the cart
            // reads $C20010, so decode the whole mirrored window rather than just $C00000-$C1FFFF.
            0xC00000..=0xCFFFFF => {
                let off = (addr & 0x1FFFE) as usize;
                if off + 1 < self.bios.len() {
                    ((self.bios[off] as u16) << 8) | self.bios[off + 1] as u16
                } else {
                    self.unmapped.get_or_insert(addr);
                    0
                }
            }
            // Backup RAM is 64 KiB mirrored across $D00000-$DFFFFF (MAME `mirror(0x0f0000)`).
            0xD00000..=0xDFFFFF => {
                let off = (addr & 0xFFFF) as usize;
                ((self.backup[off] as u16) << 8) | self.backup[off | 1] as u16
            }
            _ => {
                self.unmapped.get_or_insert(addr);
                0
            }
        }
    }

    fn write8(&mut self, addr: u32, value: u8) {
        // `KOF98_CMD_TRACE`: who advances the sound queue's write index? `$10D938` is the write
        // index, `$10D939` the read index, the queue itself is `$10D940` (`$7A46` drains it).
        if (0x10D938..=0x10D9CF).contains(&addr) && std::env::var_os("KOF98_CMD_TRACE").is_some() {
            eprintln!(
                "  [queue] ${addr:06x} = {value:#04x} from pc ${:06x} f{}",
                self.cpu_pc,
                self.cycles / FRAME_CYCLES
            );
        }
        match addr {
            0x100000..=0x1FFFFF => {
                let i = (addr - 0x100000) as usize & (WORK_RAM_SIZE - 1);
                self.work_ram[i] = value;
                self.watch_ram_hit(i, value == 0);
                self.watch_change_byte(i, value);
            }
            // MAME maps the whole $2FFFF0-$2FFFFF window to `write_banksel`; KOF '98 writes the
            // selector at $2FFFFE, so a decoder that stopped at $2FFFF1 swallowed it and the cart
            // spun at $9C5A for ever waiting for the banked window to change. A byte write keeps the
            // other lane.
            0x2FFFF0..=0x2FFFFF => {
                let mut v = self.bank as u16;
                if addr & 1 != 0 {
                    v = (v & 0xFF00) | value as u16;
                } else {
                    v = (v & 0x00FF) | ((value as u16) << 8);
                }
                self.set_bank(v);
            }
            0x320000..=0x320FFF => {
                if self.sound_writes.len() < 8 {
                    self.sound_writes.push((addr, value as u8));
                }
                // A command byte to the sound driver: latch it and raise its NMI.
                if addr & 1 == 0 {
                    self.sound_commands += 1;
                    if std::env::var_os("KOF98_CMD_TRACE").is_some() && self.sound_commands <= 400 {
                        // The routine that sends a command has no static caller, so read its caller
                        // off the 68k stack: SP points at the return address (work RAM here).
                        let sp = self.cpu_sp as usize;
                        let ret = if (0x100_000..0x110_000).contains(&sp) {
                            let i = sp - 0x100_000;
                            u32::from_be_bytes([
                                self.work_ram[i],
                                self.work_ram[i + 1],
                                self.work_ram[i + 2],
                                self.work_ram[i + 3],
                            ])
                        } else {
                            0
                        };
                        eprintln!(
                            "  [cmd68] ${value:02x} from pc ${:06x} ret ${ret:06x} f{}",
                            self.cpu_pc,
                            self.cycles / crate::bus::FRAME_CYCLES
                        );
                    }
                    self.sound.command(value as u8);
                }
            }
            0x3C0002..=0x3C0003 => self.lspc_write_byte(addr & 1 == 1, value),
            0x3D0002..=0x3D0003 => self.lspc_write_byte(addr & 1 == 1, value),
            // The calendar is written as one **byte** at the odd address $380051; on the board that
            // is word offset $28 of the I/O block (MAME: `io_control_w`, case 0x28). Without this
            // arm the byte fell through to `write16($380050)`, which decodes nothing, so every RTC
            // command (including the time-pulse rate) was silently dropped.
            0x380050..=0x380051 => {
                if self.rtc_writes.len() < 48 {
                    self.rtc_writes.push(value);
                }
                self.rtc.write(value, self.cycles)
            }
            // The watchdog lives at the odd lane of $300000 (MAME mirrors the entry across the
            // block). Games kick it from long copy/delay loops with `MOVE.b D0,$300001`. Without
            // this arm the board never reset, so KOF '97's protection check ran on and marked
            // itself failed (the backup-RAM flag that triggers the "original SNK boards" screen).
            0x300000..=0x31FFFF => {
                if addr & 1 != 0 {
                    self.kick_watchdog();
                }
            }
            _ => {
                let word = self.read16(addr & !1);
                let merged = if addr & 1 != 0 {
                    (word & 0xFF00) | value as u16
                } else {
                    (word & 0x00FF) | ((value as u16) << 8)
                };
                self.write16(addr & !1, merged);
            }
        }
    }

    fn write16(&mut self, addr: u32, value: u16) {
        let addr = addr & 0x00FF_FFFF; // see read16: the bus is 24 bits wide
                                       // The sound queue holds **16-bit entries**: the enqueue stores a word at `$10D940 + index`
                                       // and the M1's `$7A46` drains it a byte at a time, so each entry is a command plus a
                                       // parameter.
        if (0x10D938..=0x10D94F).contains(&addr) && std::env::var_os("KOF98_CMD_TRACE").is_some() {
            // The return address on the 68k stack names the routine that enqueued the entry.
            let sp = self.cpu_sp as usize;
            let ret = if (0x100_000..0x110_000).contains(&sp) {
                let i = sp - 0x100_000;
                u32::from_be_bytes([
                    self.work_ram[i],
                    self.work_ram[i + 1],
                    self.work_ram[i + 2],
                    self.work_ram[i + 3],
                ])
            } else {
                0
            };
            eprintln!(
                "  [queue16] ${addr:06x} = {value:#06x} from pc ${:06x} ret ${ret:06x} f{}",
                self.cpu_pc,
                self.cycles / FRAME_CYCLES
            );
        }
        match addr {
            0x100000..=0x1FFFFF => {
                let i = (addr - 0x100000) as usize & (WORK_RAM_SIZE - 1);
                self.work_ram[i] = (value >> 8) as u8;
                self.work_ram[i + 1] = value as u8;
                self.watch_ram_hit(i, value == 0);
                self.watch_change_byte(i, (value >> 8) as u8);
                self.watch_change_byte(i + 1, value as u8);
            }
            0x2FFFF0..=0x2FFFFF => self.set_bank(value),
            0x300000..=0x31FFFF => self.kick_watchdog(),
            0x20AAAA..=0x20AAAB => {
                if self.protection {
                    self.protection_write(value);
                }
            }
            0x320000..=0x320FFF => match addr & 0xF {
                0x00 => self.sound_command = value,
                0x02 => self.sound_reply = value,
                _ => {}
            },
            0x3A0000..=0x3A1FFF => self.system_latch(addr, value),
            0x400000..=0x7FFFFF => {
                let i =
                    (((addr - 0x400000) / 2) as usize + self.palette_bank * 0x1000) % PALETTE_WORDS;
                self.palette[i] = value;
            }
            0x380050..=0x380051 => {
                if self.rtc_writes.len() < 48 {
                    self.rtc_writes.push(value as u8);
                }
                self.rtc.write(value as u8, self.cycles)
            }
            0x3C0000..=0x3C0FFF => self.lspc_write(addr & 0x0FFF, value),
            0x3D0000..=0x3DFFFF => self.lspc_write(addr & 0x0F, value),

            0xD00000..=0xDFFFFF => {
                if !self.backup_locked {
                    let off = (addr & 0xFFFE) as usize;
                    self.backup[off] = (value >> 8) as u8;
                    self.backup[off | 1] = value as u8;
                }
            }
            _ => {}
        }
    }
}

impl Mvs {
    /// One-shot forensic: when `KOF98_WATCH_RAM` names a work-RAM address, report the PC that
    /// first writes a zero there. `cpu_pc` is the next-fetch address, i.e. the store + 2.
    fn watch_ram_hit(&mut self, i: usize, zero: bool) {
        if !zero {
            return;
        }
        // Ignore the BIOS boot clear (~$C11054 at power-on); the interesting clear is the one the
        // game does just before it blanks the list, near the 110M-cycle gate.
        if self.cycles < 100_000_000 {
            return;
        }
        let Some(w) = self.watch_ram else { return };
        let wi = (w.wrapping_sub(0x100000) as usize) & (WORK_RAM_SIZE - 1);
        if wi == i {
            eprintln!(
                "[watch] zero word into work RAM ${i:04x} from pc ${:06x} at cycles {}",
                self.cpu_pc, self.cycles
            );
            self.watch_ram = None;
        }
    }

    /// `KOF98_WATCH_CHANGE=<hex>`: log every change of this work-RAM **byte** (old -> new) with the
    /// writing PC and cycle, capped. Answers "who turns the sprite layer off, and does it come on".
    /// Debug poke: write one byte to work RAM or backup RAM, ignoring the backup lock. Used by
    /// `KOF98_POKE=<addr>:<val>[,...]` to reproduce the RAM values the MAME cheat files set (e.g.
    /// credits at `$D00034`) while we drive the menus.
    /// Diagnostic read, straight through the board's own decoder: used to show what the CPU
    /// actually fetched, which is not always what the ROM image holds.
    pub fn debug_read16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }

    pub fn debug_poke(&mut self, addr: u32, val: u8) {
        let addr = addr & 0x00FF_FFFF;
        if (0x100000..=0x1FFFFF).contains(&addr) {
            let i = (addr - 0x100000) as usize & (WORK_RAM_SIZE - 1);
            self.work_ram[i] = val;
        } else if (0xD00000..=0xDFFFFF).contains(&addr) {
            self.backup[(addr - 0xD00000) as usize] = val;
        } else {
            self.write8(addr, val);
        }
    }

    fn watch_change_byte(&mut self, i: usize, value: u8) {
        let Some(w) = self.watch_change else { return };
        let wi = (w.wrapping_sub(0x100000) as usize) & (WORK_RAM_SIZE - 1);
        if wi != i || self.watch_count >= 64 || self.cycles < self.watch_from {
            return;
        }
        let mask = self.watch_mask;
        let changed = match self.watch_last {
            Some(v) => (v & mask) != (value & mask),
            None => true,
        };
        if !changed {
            return;
        }
        let from = match self.watch_last {
            Some(v) => format!("{:02x}", v & mask),
            None => "??".into(),
        };
        eprintln!(
            "[watch] RAM ${:06x}: {from} -> {:02x} (full {value:02x}) from pc ${:06x} at cycles {}",
            0x100000 + i,
            value & mask,
            self.cpu_pc,
            self.cycles
        );
        self.watch_last = Some(value);
        self.watch_count += 1;
    }

    /// The half of palette RAM the LSPC is currently reading (MAME `set_palette_bank`: the latch
    /// bit selects offset `0x1000`, and the chip always renders from the selected bank). The
    /// renderer therefore has to be handed this slice, not the whole array: with the bank inverted
    /// the game's palette landed in the half nothing reads, and every frame came out black.
    pub fn visible_palette(&self) -> &[u16] {
        let base = (self.palette_bank * 0x1000) % PALETTE_WORDS;
        &self.palette[base..]
    }

    /// Kick the watchdog: the board will not reset for another [`WATCHDOG_CLOCKS`] 68k clocks.
    pub fn kick_watchdog(&mut self) {
        self.watchdog_deadline = self.cycles + WATCHDOG_CLOCKS;
    }

    /// A board reset caused by the watchdog (MAME's `watchdog_timer_device`, wired to
    /// `machine().schedule_reset()`).
    ///
    /// The 68k restarts from the BIOS vectors and the video/latch state returns to power-on, but
    /// **work RAM and the battery-backed backup RAM keep their contents** — which is exactly what
    /// games such as KOF '97 depend on for their protection check: they initialise the backup RAM,
    /// sit in a delay loop waiting for the reset, and only a board whose watchdog works leaves the
    /// "check failed" marker unset.
    pub fn watchdog_reset(&mut self) {
        self.watchdog_resets += 1;
        self.vblank_pending = false;
        self.raster_pending = false;
        self.irq3_pending = false;
        self.display_control = 0;
        self.display_counter = 0;
        self.raster_due = None;
        self.raster_delta = 0;
        self.bios_vectors = true;
        self.fix_from_bios = true;
        self.backup_locked = true;
        self.palette_bank = 0;
        self.sound.reset();
        self.kick_watchdog();
    }

    /// `$3C0006` read: the **vertical counter**, `AAAA AAAA A??? BCCC` (MAME
    /// `neogeo_v.cpp:get_video_control`). A runs 0xF8..0x1FF (`vpos + 0x100`, wrapping at 264);
    /// B is the PAL flag (0 = NTSC); C is the auto-animation counter, which this model does not
    /// animate, so it stays 0. Games use this to time raster effects and to wait for the beam,
    /// which is why returning a constant (or a VRAM address, as this used to) hangs them.
    fn video_control(&self) -> u16 {
        let line = (self.cycles % FRAME_CYCLES) * FRAME_LINES / FRAME_CYCLES; // 0..=263
        let mut counter = line as u16 + 0x100;
        if counter >= 0x200 {
            counter -= FRAME_LINES as u16;
        }
        // Low three bits: the sprite auto-animation counter (MAME `get_video_control`).
        (counter << 7) | (self.anim_counter & 0x07) as u16
    }

    /// The LSPC register window. Only the registers the renderer needs are decoded; the rest are
    /// accepted and ignored, because the game writes far more than the picture depends on.
    fn lspc_read(&mut self, reg: u32) -> u16 {
        match reg {
            0x0000 => self.vram_addr as u16,
            0x0002 => {
                let i = self.vram_addr as usize % VRAM_WORDS;
                self.vram[i]
            }
            0x0004 => self.vram_mod as u16,
            // $3C0006 is the video-control register, and its **read** side is the live vertical
            // counter, not whatever was last written (MAME `neogeo_v.cpp:get_video_control`):
            // `AAAA AAAA A??? BCCC` — A = raster line, B = PAL flag (0 = NTSC), C = animation.
            0x0006 => self.video_control(),
            0x000C => self.lspc_mode,
            0x0010 => self.hscroll,
            0x0012 => self.vscroll,
            _ => 0,
        }
    }

    /// A byte write to the VRAM data port: the even address is the high lane, the odd one the low
    /// lane, and the address register only advances after the low byte — which is how the BIOS
    /// writes its text, two byte stores per character.
    fn lspc_write_byte(&mut self, odd: bool, value: u8) {
        // The address register counts *words*, not bytes: it is used directly as an index into
        // VRAM (`neogeorecomp/src/lspc.c:99`, `lspc_vram[s_addr]`). Treating it as a byte address
        // put every write at half its intended offset, which is why the BIOS's text landed at
        // $3800 instead of $7000.
        let i = self.vram_addr as usize % VRAM_WORDS;
        // Diagnosis: KOF '98 blanks its own layers around frame 600 (every x-ctl becomes $be00, every
        // y-ctl 0, so the whole frame is palette index 0). Log the first zero written into the FIX map
        // ($7000) and the sprite Y-control block ($8200) together with the 68k PC that did it — that PC
        // names the code path that decided to clear the screen.
        if value == 0 && self.cycles > 110_000_000 && std::env::var_os("KOF98_VRAM_TRACE").is_some()
        {
            use std::sync::atomic::{AtomicBool, Ordering};
            static FIX: AtomicBool = AtomicBool::new(false);
            static SPR: AtomicBool = AtomicBool::new(false);
            if (0x7000..0x7500).contains(&i) && !FIX.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "[vram] first zero into FIX ${i:04x} from pc ${:06x}  pc history (oldest..newest) {:06x?}",
                    self.cpu_pc,
                    self.pc_hist.to_vec()
                );
            }
            if (0x8200..0x8700).contains(&i) && !SPR.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "[vram] first zero into sprite Y ${i:04x} from pc ${:06x}  pc history (oldest..newest) {:06x?}",
                    self.cpu_pc,
                    self.pc_hist.to_vec()
                );
                self.blank_hit = Some(i as u32);
            }
        }
        if odd {
            self.vram[i] = (self.vram[i] & 0xFF00) | value as u16;
            self.vram_addr = (self.vram_addr + self.vram_mod) % VRAM_WORDS as u32;
        } else {
            self.vram[i] = (self.vram[i] & 0x00FF) | ((value as u16) << 8);
        }
    }

    fn lspc_write(&mut self, reg: u32, value: u16) {
        match reg {
            0x0000 => self.vram_addr = value as u32,
            0x0002 => {
                let i = self.vram_addr as usize % VRAM_WORDS;
                // Diagnosis (see lspc_write_byte): the first word-wide zero written into the FIX map or
                // the sprite Y-control block, with the 68k PC that did it.
                if value == 0
                    && self.cycles > 110_000_000
                    && std::env::var_os("KOF98_VRAM_TRACE").is_some()
                {
                    use std::sync::atomic::{AtomicBool, Ordering};
                    static FIX: AtomicBool = AtomicBool::new(false);
                    static SPR: AtomicBool = AtomicBool::new(false);
                    if (0x7000..0x7500).contains(&i) && !FIX.swap(true, Ordering::Relaxed) {
                        eprintln!(
                            "[vram] first zero word into FIX ${i:04x} from pc ${:06x}  pc history (oldest..newest) {:06x?}",
                            self.cpu_pc,
                            self.pc_hist.to_vec()
                        );
                    }
                    if (0x8200..0x8700).contains(&i) && !SPR.swap(true, Ordering::Relaxed) {
                        eprintln!(
                            "[vram] first zero word into sprite Y ${i:04x} from pc ${:06x}  pc history (oldest..newest) {:06x?}",
                            self.cpu_pc,
                            self.pc_hist.to_vec()
                        );
                        self.blank_hit = Some(i as u32);
                    }
                }
                self.vram[i] = value;
                // Which 0x100-word block was written: answers "does the game ever write the
                // sprite list at $8600, and if not, where does it keep it?"
                self.vram_write_blocks[(i / 0x100).min(self.vram_write_blocks.len() - 1)] += 1;
                self.vram_addr = (self.vram_addr + self.vram_mod) % VRAM_WORDS as u32;
            }
            0x0004 => self.vram_mod = (value as u32).max(1),
            // $3C0006 carries the IRQ2 control byte in its high nibble (MAME `set_video_control`
            // -> `set_display_position_interrupt_control(data & 0x00f0)`), and the auto-animation
            // speed in bits 15..8. It must **not** touch the VRAM pointer: writing it used to
            // clobber `vram_addr`, so every VRAM write after a video-control write landed at the
            // wrong address (which is how the game's graphics init ended up drawing nothing).
            0x0006 => {
                // MAME `set_video_control`: bits 15..8 = auto-animation speed, bit 3 = animation
                // off, bits 7..4 = display-position (IRQ2) control. It must **not** touch the VRAM
                // pointer: writing it used to clobber `vram_addr`, so every VRAM write after a
                // video-control write landed at the wrong address.
                self.anim_speed = (value >> 8) as u8;
                self.anim_disabled = value & 0x0008 != 0;
                self.display_control = value & 0x00F0;
            }
            0x0008 => self.set_display_counter(true, value),
            0x000A => self.set_display_counter(false, value),
            // $3C000C is the interrupt acknowledge register (MAME `acknowledge_interrupt`): bit 0
            // clears IRQ3, bit 1 the display-position IRQ, bit 2 VBlank. The same write also feeds
            // `lspc_mode`, which the renderer reads.
            0x000C => {
                self.lspc_mode = value;
                self.ack_interrupt(value);
            }
            0x0010 => self.hscroll = value,
            0x0012 => self.vscroll = value,
            _ => {}
        }
    }

    /// Pull the palette entry `index` out as linear 8-bit RGB (the board stores 0x0GBR, 5 bits
    /// per channel with the low bit of each replicated at the top so white is white).
    pub fn palette_rgb(&self, index: usize) -> [u8; 3] {
        let v = self.palette[index % PALETTE_WORDS];
        let r = ((v >> 7) & 0x1F) as u8;
        let g = ((v >> 3) & 0x1F) as u8;
        let b = ((v & 0x0F) as u8) << 1;
        [expand5(r), expand5(g), expand5(b)]
    }
}

#[inline]
fn expand5(v: u8) -> u8 {
    // 5 bits -> 8 bits, exact at both ends (0 -> 0, 31 -> 255).
    (v << 3) | (v >> 2)
}

/// A tiny gamepad state, kept separate from the board's active-low port bits so callers do not
/// have to remember which bits are inverted.
#[derive(Clone, Copy, Default, Debug)]
pub struct Pad {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub a: bool,
    pub b: bool,
    pub c: bool,
    pub d: bool,
    pub start: bool,
    pub select: bool,
    pub coin: bool,
    /// The front end's "+/-" pair (the in-game options screen). They ride on port bits 10/11 — the same
    /// two bits the macOS presenter sends (PAD_MENU_PLUS / PAD_MENU_MINUS) — so a script and a real key
    /// press reach the board by exactly the same path.
    pub plus: bool,
    pub minus: bool,
}

impl Pad {
    /// MVS port encoding for the direction/button word (`$300000`/`$340000`): active low, bit set
    /// = released. Start, select and coin do **not** live in this word; they are read from
    /// `$380001`/`$320001` (see `status_b`/`status_a`).
    pub fn port_bits(self) -> u16 {
        let mut bits = 0xFFFFu16;
        let mut clear = |mask: u16, on: bool| {
            if on {
                bits &= !mask;
            }
        };
        clear(0x0001, self.up);
        clear(0x0002, self.down);
        clear(0x0004, self.left);
        clear(0x0008, self.right);
        clear(0x0010, self.a);
        clear(0x0020, self.b);
        clear(0x0040, self.c);
        clear(0x0080, self.d);
        clear(0x0100, self.start);
        clear(0x0200, self.coin);
        clear(0x0400, self.plus);
        clear(0x0800, self.minus);
        clear(0x1000, self.select);
        bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_protection_latch_only_answers_the_header_window() {
        // MAME installs the latch on `$00100-$00103` only. Applying it across the whole cartridge
        // range made it answer `$4e45`/`$4f2d` for every ROM read once the game reached state 1 or 2,
        // which sent KOF '98's PC into the weeds and stopped it on `illegal instruction 0x4f2d`.
        let mut mvs = Mvs::new(vec![0x11; 0x100]);
        mvs.protection = true;
        mvs.bios_vectors = false;
        let mut p = vec![0u8; 0x500000];
        p[0x100] = 0x4E;
        p[0x101] = 0x45;
        p[0x102] = 0x4F;
        p[0x103] = 0x2D;
        p[0x0F6276] = 0x34;
        p[0x0F6277] = 0xC0;
        mvs.cart.program = p;
        // State 2 asks the latch for the handshake words.
        mvs.write16(0x20AAAA, 0x00F0);
        assert_eq!(mvs.prot_state, 2);
        assert_eq!(mvs.read16(0x000100), 0x4E45, "the latch answers $100");
        assert_eq!(mvs.read16(0x000102), 0x4F2D, "and $102");
        // Anywhere else in the cartridge the ROM is what is read - not the latch.
        assert_eq!(
            mvs.read16(0x0F6276),
            0x34C0,
            "a ROM word outside $100-$103 must not be replaced by the handshake"
        );
    }

    /// The presenters hand the board one 16-bit mask. Coin and start are read from the status bytes
    /// (`$320001`/`$380001`) through `pads1`, not from the direction/button word — so the mask has to be
    /// decoded into `pads1` too. This pins the bug where pressing 2 (coin) or 3 (start) did nothing.
    #[test]
    fn coin_start_and_select_reach_the_status_bytes() {
        let mut mvs = Mvs::new(vec![0; 0x100]);
        // All released.
        mvs.set_p1_bits(0xFFFF);
        assert_eq!(
            mvs.status_a() & 0x03,
            0x03,
            "no coin pressed: coin lines stay high"
        );
        assert_eq!(mvs.status_b() & 0x03, 0x03, "no start/select pressed");

        // Coin (bit 9) and start (bit 8) pressed; everything else released.
        mvs.set_p1_bits(0xFFFF & !(0x0200 | 0x0100));
        assert!(mvs.pads1.coin && mvs.pads1.start);
        assert_eq!(
            mvs.status_a() & 0x01,
            0x00,
            "$320001 bit 0 goes low on coin"
        );
        assert_eq!(
            mvs.status_b() & 0x01,
            0x00,
            "$380001 bit 0 goes low on start"
        );

        // Select is port bit 12 now: bits 10/11 belong to the front end's +/- pair (the same two bits the
        // macOS presenter sends), so a script and a real key press travel the same path.
        mvs.set_p1_bits(0xFFFF & !0x1000);
        assert_eq!(
            mvs.status_b() & 0x02,
            0x00,
            "$380001 bit 1 goes low on select"
        );

        // And the direction/button word still reflects the same mask.
        mvs.set_p1_bits(0xFFFF & !(0x0001 | 0x0010));
        assert_eq!(
            mvs.read16(0x300000) & 0x0011,
            0x0000,
            "up + A read low at $300000"
        );
    }

    #[test]
    fn palette_expands_to_full_range() {
        let mvs = Mvs::new(vec![0; 0x100]);
        // 0x0GBR: red 31 -> 0xF800, green 31 -> 0x07C0, blue 15 -> 0x000F
        assert_eq!(expand5(0), 0);
        assert_eq!(expand5(31), 255);
        let _ = mvs.palette_rgb(0);
    }

    #[test]
    fn word_pattern_survives_at_the_middle_of_work_ram() {
        // The BIOS's RAM test writes $5555 as a word and reads it back; its own diagnostic buffer
        // reported a mismatch at $108000, so pin the behaviour there.
        use crate::cpu::Bus;
        let mut mvs = Mvs::new(vec![0; 0x100]);
        for addr in [0x100000u32, 0x108000, 0x10FFFE] {
            mvs.write16(addr, 0x5555);
            assert_eq!(mvs.read16(addr), 0x5555, "word pattern at {addr:#08x}");
        }
        mvs.write16(0x108000, 0x0000);
        mvs.write8(0x108000, 0x55);
        assert_eq!(mvs.read16(0x108000), 0x5500, "byte lane at an even address");
        mvs.write8(0x108001, 0x55);
        assert_eq!(mvs.read16(0x108000), 0x5555);
    }

    #[test]
    fn work_ram_round_trips_both_endiannesses() {
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.write16(0x100000, 0x1234);
        assert_eq!(mvs.read16(0x100000), 0x1234);
        mvs.write8(0x100000, 0xAB);
        assert_eq!(mvs.read8(0x100000), 0xAB);
        assert_eq!(mvs.read16(0x100000), 0xAB34);
    }

    #[test]
    fn the_watchdog_is_kicked_by_writes_to_300001() {
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.cycles = 1000;
        mvs.write8(0x300001, 0);
        assert_eq!(mvs.watchdog_deadline, 1000 + WATCHDOG_CLOCKS);
        mvs.cycles = 5000;
        mvs.write8(0x300001, 0x5A);
        assert_eq!(mvs.watchdog_deadline, 5000 + WATCHDOG_CLOCKS);
        // Even addresses in the block are not the watchdog.
        mvs.cycles = 9000;
        mvs.write8(0x300000, 0);
        assert_eq!(mvs.watchdog_deadline, 5000 + WATCHDOG_CLOCKS);
    }

    #[test]
    fn a_watchdog_reset_keeps_ram_and_clears_the_latches() {
        // This is the protection check the games rely on: the board resets while the cartridge
        // sits in its delay loop, and the RAM (including the backup flag) survives the reset.
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.work_ram[0] = 0x12;
        mvs.backup[0x100] = 0x01;
        mvs.display_control = 0x00F0;
        mvs.bios_vectors = false;
        mvs.fix_from_bios = false;
        mvs.backup_locked = false;
        mvs.palette_bank = 1;
        mvs.cycles = 12345;
        mvs.watchdog_reset();
        assert_eq!(mvs.work_ram[0], 0x12, "work RAM survives a reset");
        assert_eq!(mvs.backup[0x100], 0x01, "backup RAM survives a reset");
        assert_eq!(mvs.display_control, 0);
        assert!(
            mvs.bios_vectors,
            "the 68k must restart from the BIOS vectors"
        );
        assert!(mvs.fix_from_bios);
        assert!(mvs.backup_locked);
        assert_eq!(mvs.palette_bank, 0);
        assert_eq!(mvs.watchdog_resets, 1);
        assert_eq!(mvs.watchdog_deadline, 12345 + WATCHDOG_CLOCKS);
    }

    #[test]
    fn backup_ram_only_accepts_writes_while_unlocked() {
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.write16(0xD00100, 1);
        assert_eq!(
            mvs.read16(0xD00100),
            0,
            "locked backup RAM must ignore writes"
        );
        mvs.backup_locked = false;
        mvs.write16(0xD00100, 1);
        assert_eq!(mvs.read16(0xD00100), 1);
    }

    #[test]
    fn video_control_reads_the_vertical_counter() {
        let mut mvs = Mvs::new(vec![0; 0x100]);
        // Start of the frame: vpos 0 -> counter 0x100.
        mvs.cycles = 0;
        assert_eq!(mvs.read16(0x3C0006), 0x100 << 7);
        // The counter must advance with time and stay inside MAME's 0xF8..0x1FF window.
        let mut seen = std::collections::BTreeSet::new();
        for part in 1..8 {
            mvs.cycles = FRAME_CYCLES * part / 8;
            let counter = mvs.read16(0x3C0006) >> 7;
            assert!(
                (0xF8..=0x1FF).contains(&counter),
                "counter {counter:#05x} out of range at {part}/8"
            );
            seen.insert(counter);
        }
        assert!(seen.len() > 1, "the vertical counter must move");
        // The last line wraps below 0x100, as MAME's `v_counter - NEOGEO_VTOTAL` does.
        mvs.cycles = FRAME_CYCLES - 1;
        let last = mvs.read16(0x3C0006) >> 7;
        assert!((0xF8..0x100).contains(&last), "wrap gave {last:#05x}");
        // Writing the control register must not disturb the VRAM pointer.
        mvs.write16(0x3C0000, 0x1234);
        mvs.write16(0x3C0006, 0x4000);
        assert_eq!(mvs.read16(0x3C0000), 0x1234);
        assert_eq!(mvs.display_control, 0x0000, "$4000 has no bits 4-7");
        mvs.write16(0x3C0006, 0x0070);
        assert_eq!(mvs.display_control, 0x0070);
    }

    #[test]
    fn auto_animation_advances_every_speed_plus_one_frames() {
        // MAME `auto_animation_timer_callback`: hold `speed` frames, then bump.
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.anim_speed = 0;
        mvs.anim_counter = 0;
        for expected in [1u8, 2, 3] {
            mvs.tick_animation();
            assert_eq!(mvs.anim_counter, expected);
        }
        // speed = 2: one frame of hold + two of decrement, so it moves on every third frame.
        mvs.anim_speed = 2;
        mvs.anim_counter = 0;
        mvs.anim_frame_counter = 0;
        let mut seen = Vec::new();
        for _ in 0..7 {
            mvs.tick_animation();
            seen.push(mvs.anim_counter);
        }
        assert_eq!(seen, vec![1, 1, 1, 2, 2, 2, 3]);
    }

    #[test]
    fn video_control_reports_the_animation_counter() {
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.anim_counter = 5;
        assert_eq!(mvs.read16(0x3C0006) & 0x0007, 5);
        // Writing the control register sets speed (bits 15..8) and the disable bit.
        mvs.write16(0x3C0006, 0x4000);
        assert_eq!(mvs.anim_speed, 0x40);
        assert!(!mvs.anim_disabled);
        mvs.write16(0x3C0006, 0x0008);
        assert!(mvs.anim_disabled, "bit 3 switches the animation off");
    }

    #[test]
    fn pad_bits_are_active_low() {
        let pad = Pad {
            up: true,
            a: true,
            ..Default::default()
        };
        let bits = pad.port_bits();
        assert_eq!(bits & 0x0001, 0);
        assert_eq!(bits & 0x0010, 0);
        assert_eq!(bits & 0x0002, 0x0002);
    }

    #[test]
    fn a_supplied_system_rom_is_mapped_at_c00000() {
        use crate::cpu::Bus;
        let mut mvs = Mvs::new(vec![0u8; 0x100]);
        assert_eq!(
            mvs.read16(0x00C0_0204),
            0,
            "no system ROM yet, reads as zero"
        );
        assert!(
            mvs.unmapped.is_some(),
            "and the address is reported as unmapped"
        );

        let mut bios = vec![0u8; 0x20000];
        bios[0x204] = 0x4E;
        bios[0x205] = 0x71; // NOP at $C00204 in the system ROM
        mvs.set_bios(bios, Vec::new());
        assert_eq!(
            mvs.read16(0x00C0_0204),
            0x4E71,
            "the system ROM must serve this address"
        );
        // The bus is 24 bits wide: bits 31..24 are not decoded, so a 32-bit access with junk in the
        // top byte must reach the same byte. ($C0000204 would NOT: its low 24 bits are $000204.)
        assert_eq!(
            mvs.read16(0xFFC0_0204),
            0x4E71,
            "top byte must be ignored, as on hardware"
        );
        assert!(mvs.unmapped.is_none(), "and the board is no longer stuck");
    }

    #[test]
    fn vram_address_register_is_a_word_index() {
        // The register counts words, so $0100 must index vram[0x100] — not vram[0x80], which is
        // where a byte-address reading put it and why the BIOS's text landed at half offset.
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.lspc_write(0x0000, 0x0100);
        mvs.lspc_write(0x0004, 1);
        mvs.lspc_write(0x0002, 0xBEEF);
        assert_eq!(mvs.vram[0x100], 0xBEEF);
        assert_eq!(mvs.lspc_read(0x0000), 0x0101);
    }

    #[test]
    fn kof98_protection_overrides_the_header_at_100() {
        // The encrypted cart's ALTERA overlay (MAME: prot_kof98.cpp). With no handshake the header
        // reads straight from the ROM; after $0090 or $00F0 is written to $20AAAA it answers with
        // the fixed words instead.
        use crate::cpu::Bus;
        let mut program = vec![0u8; 0x500000];
        // "NE" "O-" as big-endian words at $100/$102 (the loader leaves this byte order).
        program[0x100] = 0x4E;
        program[0x101] = 0x45;
        program[0x102] = 0x4F;
        program[0x103] = 0x2D;
        let mut mvs = Mvs::new(program);
        mvs.protection = true; // what the encrypted-set loader sets

        assert_eq!(mvs.read16(0x000100), 0x4E45);
        assert_eq!(mvs.read16(0x000102), 0x4F2D);

        mvs.write16(0x20AAAA, 0x0090);
        assert_eq!(mvs.read16(0x000100), 0x00C2);
        assert_eq!(mvs.read16(0x000102), 0x00FD);

        mvs.write16(0x20AAAA, 0x00F0);
        assert_eq!(mvs.read16(0x000100), 0x4E45);
        assert_eq!(mvs.read16(0x000102), 0x4F2D);
    }

    #[test]
    fn dip_switches_read_all_off_at_300001() {
        // $300001 is the DIP switch byte on the single-slot MVS. All off is $FF, which keeps
        // "Setting Mode" off; when this fell through to the open bus the BIOS sometimes read it as
        // On and entered its SETUP menu instead of booting the cartridge.
        use crate::cpu::Bus;
        let mut mvs = Mvs::new(vec![0; 0x100]);
        assert_eq!(mvs.read8(0x300001), 0xFF);
    }

    #[test]
    fn protection_is_absent_when_the_cart_is_not_encrypted() {
        use crate::cpu::Bus;
        let mut program = vec![0u8; 0x500000];
        program[0x100] = 0x4E;
        program[0x101] = 0x45;
        let mut mvs = Mvs::new(program); // protection defaults to false
        mvs.write16(0x20AAAA, 0x0090);
        assert_eq!(
            mvs.read16(0x000100),
            0x4E45,
            "a plain cart keeps its header"
        );
    }

    #[test]
    fn calendar_byte_writes_reach_the_rtc() {
        // The BIOS bit-bangs the uPD4990A with `MOVE.b Dn,$380051` — a **byte** write at an odd
        // address. It used to fall through to `write16($380050)` and vanish; every RTC command was
        // dropped. Pin that the byte now lands on the calendar.
        use crate::cpu::Bus;
        let mut mvs = Mvs::new(vec![0; 0x100]);
        mvs.write8(0x380051, 0x03);
        assert_eq!(mvs.rtc_writes, vec![0x03]);
    }
}

/// The MVS calendar: a uPD4990A, reached through three bit-banged lines (data in, clock, strobe)
/// and read back as one data-out bit sampled against a time-pulse bit.
///
/// The command set and the shift protocol follow the working implementation of this board
/// (`neogeorecomp/src/io.c:37-71`). Only what the BIOS uses at boot is modelled: loading the time
/// (command 3), the four time-pulse rates, and the serial read-back.
pub struct Rtc {
    din: bool,
    clk: bool,
    stb: bool,
    cmd_shift: u8,
    mode: u8,
    reg: u64,
    /// Half period of the time-pulse line, in 68k cycles.
    tp_half: u64,
}

impl Rtc {
    pub fn new() -> Self {
        // Power-on state: 64 Hz time pulse, i.e. half a period every 93,750 68k cycles. The BIOS waits
        // for a TP edge without ever writing the port first, so a slow default made it time out and
        // fall into its "no calendar" error path.
        Self {
            din: false,
            clk: false,
            stb: false,
            cmd_shift: 0,
            mode: 0,
            reg: 0,
            tp_half: 93_750,
        }
    }

    /// One write to the calendar port: bit 0 data in, bit 1 clock, bit 2 strobe.
    pub fn write(&mut self, value: u8, cycles: u64) {
        let din = value & 1 != 0;
        let clk = (value >> 1) & 1 != 0;
        let stb = (value >> 2) & 1 != 0;
        self.din = din;
        if clk && !self.clk {
            self.cmd_shift = (self.cmd_shift >> 1) | ((din as u8) << 3);
            if self.mode == 1 {
                self.reg = (self.reg >> 1) | ((din as u64) << 47);
            }
        }
        if stb && !self.stb {
            self.exec(self.cmd_shift & 0x0F, cycles);
        }
        self.clk = clk;
        self.stb = stb;
    }

    fn exec(&mut self, command: u8, _cycles: u64) {
        const TP_HZ: [u64; 4] = [64, 256, 2048, 4096];
        const TP_SEC: [u64; 4] = [1, 10, 30, 60];
        self.mode = command;
        match command {
            3 => self.reg = Self::now_bcd(),
            4..=7 => self.tp_half = 12_000_000 / TP_HZ[(command - 4) as usize] / 2,
            8..=0xB => self.tp_half = 12_000_000 * TP_SEC[(command - 8) as usize] / 2,
            _ => {}
        }
        let _ = command;
    }

    /// The host clock, packed the way the chip reports it: seconds, minutes, hours, day, weekday,
    /// month, year (BCD where the field is numeric).
    fn now_bcd() -> u64 {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // A civil-time conversion without a calendar library: days since the epoch, then the
        // usual 400/100/4/1 leap-year walk.
        let days = (secs / 86_400) as i64;
        let mut rem = (secs % 86_400) as u32;
        let hour = rem / 3600;
        rem %= 3600;
        let minute = rem / 60;
        let second = rem % 60;
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = if month <= 2 { y + 1 } else { y };
        let bcd = |v: u32| -> u64 { (((v / 10) << 4) | (v % 10)) as u64 };
        bcd(second)
            | (bcd(minute) << 8)
            | (bcd(hour) << 16)
            | (bcd(day as u32) << 24)
            | ((days.rem_euclid(7) as u64 & 0xF) << 32)
            | (((month as u64) & 0xF) << 36)
            | (bcd((year % 100) as u32) << 40)
    }

    pub fn tp(&self, cycles: u64) -> bool {
        (cycles / self.tp_half.max(1)) & 1 == 1
    }

    pub fn data_out(&self, cycles: u64) -> bool {
        if self.mode == 1 {
            self.reg & 1 != 0
        } else {
            (cycles / 6_000_000) & 1 == 1
        }
    }
}

impl Default for Rtc {
    fn default() -> Self {
        Self::new()
    }
}
