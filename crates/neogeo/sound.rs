//! The MVS sound board: a Z80, 2 KiB of RAM, the cartridge's `M1` program banked into four
//! windows, and the one-byte command/reply link with the 68000.
//!
//! The wiring follows the working implementation of this board (`neogeorecomp/src/audio.c`):
//!
//! * RAM is **2 KiB**, mirrored across `$0000-$7FFF` and `$F800-$FFFF`;
//! * four windows are banked from the `M1` ROM: `$8000` (16 KiB), `$C000` (8 KiB), `$E000` (4 KiB),
//!   `$F000` (2 KiB). The bank comes from the **high byte of the port address** of an `IN`/`OUT`,
//!   so `LD A,n / IN A,(k)` selects bank `n` for window `k`;
//! * port `$00` reads the 68000's command byte and write clears it; port `$0C` writes the reply
//!   byte the 68000 reads back; port `$08` enables the NMI;
//! * a 68000 command raises an **NMI**, which is how the driver is entered.
//!
//! The bank arithmetic uses the file size, not a fixed 64 KiB: KOF '97 selects banks
//! `$08000-$0F000`, and adding a constant `0x10000` to those was the v0.1.1 bug that silenced the
//! character-select music in the reference port.

use crate::z80::{Z80Bus, Z80Error, Z80};

/// The Z80 runs at a third of the 68000's clock on this board.
pub const Z80_CLOCK_DIVISOR: u64 = 3;

pub struct Sound {
    pub z80: Z80,
    /// 2 KiB of sound RAM, mapped at `$F800-$FFFF` and nowhere else.
    ram: Vec<u8>,
    /// The cartridge's `M1` sound program.
    m1: Vec<u8>,
    /// The BIOS's own sound program (`sm1.sm1`), which the Z80 runs at power-on.
    sm1: Vec<u8>,
    /// The ADPCM sample ROM. ADPCM-B's `$18` data register reads it as a side effect (a "dummy
    /// read" cycle), so the write path needs it; `Sound` holds it rather than threading it through
    /// every `run` call.
    samples: Vec<u8>,
    /// Which of the two the Z80 sees; a system-latch bit switches it.
    pub use_bios_sound: bool,
    banks: [u32; 4],
    command: u8,
    reply: u8,
    nmi_enabled: bool,
    /// Command pending, and the current level of (enabled && pending): the NMI is raised on the rise
    /// of that line, not on every command write or enable write.
    nmi_pending: bool,
    nmi_line: bool,
    /// `KOF98_SND_DI_AFTER=<frame>`: diagnostic, see `run`.
    di_after: Option<u64>,
    /// Counts of the two outcomes of the M1's note dispatcher at `$0368`: `$0391` continues to the
    /// key-on path (`$1FD5` -> `$03F5` -> `$0232`), `$03AA` is the note-off path taken when the note
    /// value is 0. Their ratio is "how much music is the engine actually being asked to play".
    pub note_on_path: u64,
    pub note_off_path: u64,
    /// Exit counts of the M1 song loader at `$0AC0`: `$0ADC` = no entry in the pointer table,
    /// `$0AED` = a higher-priority song is already playing, `$0B0D` = the call that starts it.
    pub song_no_entry: u64,
    pub song_busy: u64,
    pub song_start: u64,
    /// `$10B3` = "stop every channel" (it clears `$FD0A`, the "a song is playing" flag).
    pub stop_all: u64,
    /// How many opcode fetches have been echoed to the console (capped).
    op_logged: u32,
    /// `KOF98_Z80_PC_SAMPLE=<frame>`: histogram of Z80 PC buckets over that frame.
    z80_sample_frame: Option<u64>,
    z80_pages: Vec<u32>,
    /// Histogram of the note value (D) at the M1's note dispatcher `$0368`. If this is nearly all
    /// zero, the song is asking for silence, not for notes.
    pub note_value_hist: [u32; 256],
    /// Histogram of every register *address* the driver latches (port `$04`), so "which registers does it
    /// ever touch" is answered without the value side. A missing `$30-$8F` here means the instrument's
    /// envelope/multiple registers are never programmed at all.
    pub addr_latch_hist: [u32; 256],
    /// How many `$04` latches were followed by another `$04` before any `$05` data write: the pair was
    /// broken, which belongs to a real 1:1 relationship on hardware.
    pub orphan_latch: u64,
    /// Port of the previous YM write (`4..=7`, or 0 for none).
    last_ym_port: u8,
    /// The last opcode the interpreter could not run, for the board's diagnostics.
    pub last_error: Option<Z80Error>,
    /// The sound chip, as much of it as the driver's start-up needs.
    pub ym: Ym2610,
    /// How often the driver read and wrote each I/O port: the port it spins on is the one it waits
    /// for, which answers "what is the Z80 stuck on" without a disassembler.
    pub port_in_counts: [u64; 256],
    pub port_out_counts: [u64; 256],
    /// Diagnostics only: a ring of the last steps, dumped when the driver first reaches the address
    /// it was seen spinning on.
    /// How many program fetches the Z80 has made: a flat zero across a long run means the driver is
    /// never stepped, which is a wiring fault rather than a driver problem.
    pub reads: usize,
    /// How many `KOF98_SND_EVENTS` lines have been emitted (capped).
    event_count: u32,
    /// The executing Z80's cycle counter. `port_out` runs while the CPU is moved out of `self.z80`
    /// (see `run`), so the clock has to be carried alongside.
    step_clock: u64,
    /// The PC of the instruction being executed (same reason as `step_clock`).
    step_pc: u16,
    /// SP of the instruction being executed; its top word is the caller of the helper at `$26AE`.
    step_sp: u16,
    /// HL of the instruction being executed (the script pointer at the music interpreter).
    step_hl: u16,
    /// Which program addresses the Z80 has executed: intersected with the reply stores it says whether
    /// the driver ever reaches the point where it answers the 68000.
    pub visited: Vec<bool>,
    /// How many times the driver wrote the first byte of its NMI command table ($FD25). Zero means the
    /// table was never built, so a dispatched command has nowhere to go.
    pub fd25_writes: u64,
    /// The BGM chain state the M1 keeps: `$FA1D` is a countdown, `$FA1E` a segment pointer. Counting the
    /// writes to them answers "does anything re-arm the music?" — `$0799` only starts the next segment
    /// while `$FA1D` is non-zero.
    pub fa1d_writes: u64,
    pub fa1e_writes: u64,
    /// 68k cycles handed to the sound board so far; the Z80 target is `z80_clock_accum / 3`. Accumulating
    /// here (instead of adding to `z80.cycles` per call) keeps the Z80 clock in step with the 68k one.
    z80_clock_accum: u64,
    ram_fail_seen: bool,
    trace_vec: [bool; 2],
}

impl Sound {
    pub fn new(m1: Vec<u8>) -> Self {
        let mut sound = Self {
            z80: Z80::new(),
            ram: vec![0; 0x800],
            m1,
            samples: Vec::new(),
            sm1: Vec::new(),
            use_bios_sound: true,
            // The power-on banks the hardware starts with.
            banks: [0x1E * 0x800, 0x0E * 0x1000, 0x06 * 0x2000, 0x02 * 0x4000],
            command: 0,
            reply: 0,
            nmi_enabled: false,
            nmi_pending: false,
            nmi_line: false,
            last_error: None,
            di_after: std::env::var("KOF98_SND_DI_AFTER")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok()),
            note_on_path: 0,
            note_off_path: 0,
            song_no_entry: 0,
            song_busy: 0,
            song_start: 0,
            stop_all: 0,
            op_logged: 0,
            z80_sample_frame: std::env::var("KOF98_Z80_PC_SAMPLE")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok()),
            z80_pages: vec![0u32; 0x1000],
            note_value_hist: [0; 256],
            addr_latch_hist: [0; 256],
            orphan_latch: 0,
            last_ym_port: 0,
            ym: Ym2610::default(),
            port_in_counts: [0; 256],
            port_out_counts: [0; 256],
            reads: 0,
            event_count: 0,
            step_clock: 0,
            step_pc: 0,
            step_sp: 0,
            step_hl: 0,
            visited: vec![false; 0x10000],
            fd25_writes: 0,
            fa1d_writes: 0,
            fa1e_writes: 0,
            z80_clock_accum: 0,
            ram_fail_seen: false,
            trace_vec: [false; 2],
        };
        sound.reset();
        sound
    }

    /// Give the board the BIOS's sound program (run at power-on in place of the cartridge's M1).
    /// Give the board the ADPCM sample ROM (`V1`..). Only the `$18` dummy-read path needs it.
    pub fn set_samples(&mut self, samples: Vec<u8>) {
        self.samples = samples;
    }

    pub fn set_bios_sound(&mut self, sm1: Vec<u8>) {
        self.sm1 = sm1;
        // Power-on state, as on the board: the system latch's fix/Z80 ROM bit starts at 0, which
        // selects the **BIOS** `sm1`. The cartridge's M1 takes over when the BIOS writes the latch
        // (`$3A0011` bit 4 = 1); `set_use_bios_sound` then restarts the Z80 so the cart driver runs
        // from its reset vector (`neogeorecomp/src/audio.c`, `audio_select_bios_rom`).
        self.use_bios_sound = !self.sm1.is_empty();
    }

    /// The system latch's fix/Z80 ROM select (`$3A0000` bit 4, 1 = cartridge). On the board this only
    /// swaps the ROM bank at `$0000-$7FFF`: the Z80 keeps running, with its PC and RAM from the other
    /// driver (MAME `set_use_cart_audio` -> `m_bank_audio_main->set_entry`, no CPU reset).
    pub fn set_use_bios_sound(&mut self, bios: bool) {
        if bios != self.use_bios_sound {
            self.use_bios_sound = bios;
            if std::env::var("KOF98_SND_TRACE").is_ok() {
                eprintln!(
                    "  [snd] Z80 ROM bank -> {} at pc ${:04x} iff1={}",
                    if bios { "BIOS sm1" } else { "cartridge M1" },
                    self.z80.pc,
                    self.z80.iff1
                );
            }
            // Experiment (`docs/AUDIO-EVENTS.md`): does restarting the Z80 at the handover reproduce
            // MAME's quiet timer? MAME itself does not reset, but its handover lands the Z80
            // interrupt-disabled; a clean M1 boot is the equivalent state.
            if std::env::var_os("KOF98_SND_RESET_ON_SWITCH").is_some() {
                let (command, reply) = (self.command, self.reply);
                self.reset();
                self.command = command;
                self.reply = reply;
                self.use_bios_sound = bios;
            }
        }
    }

    /// Every `OUT ($0C),A` in the program with whether the driver executed it. The reply to the 68000
    /// is one of these; if none is reached, the code that should reach it is gated on something the
    /// model does not provide.
    pub fn reply_points(&self) -> Vec<(usize, bool)> {
        let rom = self.rom();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i + 1 < rom.len() {
            if rom[i] == 0xD3 && rom[i + 1] == 0x0C {
                out.push((i, self.visited.get(i).copied().unwrap_or(false)));
                if out.len() >= 24 {
                    break;
                }
            }
            i += 1;
        }
        out
    }

    /// Diagnostics: a hex dump of sound RAM (addresses $F800-$FFFF map to 0..0x7FF).
    /// One byte of the sound RAM (diagnostics: the M1 keeps its music chain state at `$FA1D`/`$FA1E`).
    pub fn ram_byte(&self, addr: u16) -> u8 {
        self.ram[(addr as usize) & 0x7FF]
    }

    /// `KOF98_Z80_PC_SAMPLE=<frame>`: the hottest 16-byte PC buckets of the sampled frame.
    pub fn z80_hot_buckets(&self) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = self
            .z80_pages
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(i, n)| (i as u32 * 16, *n))
            .collect();
        v.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        v.truncate(8);
        v
    }

    /// The whole 2 KiB of sound RAM, for before/after snapshots (`KOF98_SND_SNAP_AT`).
    pub fn ram(&self) -> &[u8] {
        &self.ram
    }

    pub fn ram_debug(&self, from: u16, len: usize) -> String {
        let base = (from as usize) & 0x7FF;
        let mut out = String::new();
        for i in 0..len {
            if i % 16 == 0 {
                out.push_str(&format!("\n      {:#06x}:", 0xF800 | ((base + i) & 0x7FF)));
            }
            out.push_str(&format!(" {:02x}", self.ram[(base + i) & 0x7FF]));
        }
        out
    }

    /// Diagnostics: which program the Z80 is executing and its first bytes.
    pub fn rom_debug(&self) -> (&'static str, usize, [u8; 4]) {
        let r = self.rom();
        let mut first = [0u8; 4];
        for (i, slot) in first.iter_mut().enumerate() {
            *slot = r.get(i).copied().unwrap_or(0);
        }
        (
            if self.use_bios_sound { "sm1" } else { "m1" },
            r.len(),
            first,
        )
    }

    fn rom(&self) -> &[u8] {
        if self.use_bios_sound && !self.sm1.is_empty() {
            &self.sm1
        } else {
            &self.m1
        }
    }

    pub fn reset(&mut self) {
        self.z80 = Z80::new();
        self.ram.iter_mut().for_each(|b| *b = 0);
        self.banks = [0x1E * 0x800, 0x0E * 0x1000, 0x06 * 0x2000, 0x02 * 0x4000];
        self.command = 0;
        self.reply = 0;
        self.nmi_enabled = false;
        self.nmi_pending = false;
        self.nmi_line = false;
        self.last_error = None;
    }

    /// The 68000 writes a command: latch it and raise the NMI, which is how the driver wakes up.
    /// The NMI is **edge-triggered** on the rise of (enabled && command pending), so a command that
    /// arrives before the driver enables the line still wakes it when the enable write lands.
    pub fn command(&mut self, value: u8) {
        self.command = value;
        self.nmi_pending = true;
        if std::env::var("KOF98_SND_TRACE").is_ok() {
            eprintln!(
                "  [snd] 68k command {value:#04x}, nmi_enabled={}",
                self.nmi_enabled
            );
        }
        self.update_nmi();
    }

    fn update_nmi(&mut self) {
        let line = self.nmi_enabled && self.nmi_pending;
        if line && !self.nmi_line {
            self.z80.nmi_pending = true;
        }
        self.nmi_line = line;
    }

    /// The 68000 reads the driver's reply.
    pub fn reply(&self) -> u8 {
        self.reply
    }

    /// Byte offset inside `M1` for a window read, using the file size as the bank mask (the v0.1.1
    /// fix in the reference port: the mask must come from the ROM, not from a constant).
    fn rom_offset(&self, window: usize, addr: u16) -> Option<usize> {
        const WINDOW_MASK: [u16; 4] = [0x07FF, 0x0FFF, 0x1FFF, 0x3FFF];
        let rom = self.rom();
        let size = rom.len();
        if size == 0 {
            return None;
        }
        // The mask must come from the ROM's size, not from a constant: the KOF '97 recompilation's
        // "M1 bank-mask" bug was exactly that, and its working code uses `(size - 1) & 0x3FFFF` with no
        // base offset (the `$0000-$7FFF` window is served separately, below).
        let mask = (size.wrapping_sub(1)) & 0x3FFFF;
        let off = (self.banks[window] & mask as u32) + (addr as u32 & WINDOW_MASK[window] as u32);
        Some(off as usize % size)
    }

    /// Run the Z80 for `clocks` (68k clocks), i.e. a third as many Z80 clocks. Returns the Z80
    /// clocks actually executed. The instruction budget bounds a bad program.
    pub fn run(&mut self, clocks_68k: u64) -> u64 {
        // The Z80 runs at a third of the 68000 clock. `target` is an *accumulated* Z80 clock: callers hand
        // in 68k cycles per instruction (a few at a time), so deriving the target from `z80.cycles` each
        // call let rounding (`budget.max(1)`) inflate the clock and made the YM timers fire ~5x too often
        // (measured 74,299 timer IRQs where the programmed period implies ~14,900).
        self.z80_clock_accum += clocks_68k;
        let target = self.z80_clock_accum / Z80_CLOCK_DIVISOR;
        let mut guard = 0u32;
        while self.z80.cycles < target && guard < 4_000 {
            guard += 1;
            // The sound chip's timers run on Z80 clocks and raise the interrupt the driver's main
            // loop waits for. Ticking them here (rather than on a status read) is what lets the
            // driver come out of its wait and answer the 68000.
            if self.ym.tick(self.z80.cycles) {
                self.z80.irq_pending = true;
            }
            // The BIOS driver checks its own RAM and jumps to $0EB7 when that check fails; landing there
            // means the Z80 or the sound RAM is still wrong.
            if !self.ram_fail_seen && self.z80.pc == 0x0EB7 {
                self.ram_fail_seen = true;
                eprintln!(
                    "  [sound] driver RAM check FAILED (reached $0EB7) at {} cycles",
                    self.z80.cycles
                );
            }
            self.visited[(self.z80.pc as usize) & 0xFFFF] = true;
            if self.z80_sample_frame
                == Some(self.z80.cycles / (crate::bus::FRAME_CYCLES / Z80_CLOCK_DIVISOR))
            {
                self.z80_pages[((self.z80.pc as usize) >> 4) & 0xFFF] += 1;
            }
            if std::env::var("KOF98_SND_TRACE").is_ok()
                && (self.z80.pc == 0x0066 || self.z80.pc == 0x0038)
                && !self.trace_vec[if self.z80.pc == 0x0066 { 0 } else { 1 }]
            {
                self.trace_vec[if self.z80.pc == 0x0066 { 0 } else { 1 }] = true;
                eprintln!(
                    "  [snd] Z80 entered vector pc={:#06x} iff1={} cycles={}",
                    self.z80.pc, self.z80.iff1, self.z80.cycles
                );
            }
            let mut cpu = std::mem::replace(&mut self.z80, Z80::new());
            let irq_before = cpu.irq_taken;
            // Diagnostic experiment (`docs/AUDIO-EVENTS.md`): MAME stops taking the timer IRQ at
            // frame ~149 and never writes `$27` again. `KOF98_SND_DI_AFTER=<frame>` drops IFF1 after
            // that frame to test whether the extra IRQs are what keys the extra samples.
            if let Some(after) = self.di_after {
                if cpu.cycles / (crate::bus::FRAME_CYCLES / Z80_CLOCK_DIVISOR) >= after {
                    cpu.iff1 = false;
                }
            }
            self.step_clock = cpu.cycles;
            self.step_pc = cpu.pc;
            self.step_sp = cpu.sp;
            self.step_hl = ((cpu.h as u16) << 8) | cpu.l as u16;
            // `KOF98_SND_EVENTS`: at `$1C65` the music interpreter has just fetched a script byte into A
            // and is about to test it against `$FF` (end of script). Logging it shows the script the
            // driver is actually running, and whether it ends immediately.
            if cpu.pc == 0x1C65 && self.event_count < 20_000 {
                self.event("OP", cpu.cycles, cpu.a as u16);
                self.op_logged += 1;
                if self.op_logged <= 200 {
                    eprintln!("  [op] {:#04x} from ${:#06x}", cpu.a, self.step_hl);
                }
            }
            match cpu.pc {
                0x0391 => self.note_on_path += 1,
                0x03AA => self.note_off_path += 1,
                0x0368 => self.note_value_hist[cpu.d as usize & 0xFF] += 1,
                0x0ADC => self.song_no_entry += 1,
                0x0AED => self.song_busy += 1,
                0x0B0D => self.song_start += 1,
                0x10B3 => self.stop_all += 1,
                _ => {}
            }
            let outcome = cpu.step(self);
            self.z80 = cpu;
            if self.z80.irq_taken != irq_before {
                let (pc, cyc) = (self.z80.pc, self.z80.cycles);
                self.event("IRQ", cyc, pc);
            }
            if let Err(e) = outcome {
                if self.last_error.is_none() {
                    self.last_error = Some(e.clone());
                    eprintln!("[sound] {e}");
                }
                break;
            }
        }
        self.z80.cycles
    }
}

impl Sound {
    /// `KOF98_SND_EVENTS=1`: one line per event that decides the music, in order, so this board's log
    /// can be diffed against MAME's for the same input (`docs/AUDIO-EVENTS.md`).
    ///
    /// ```text
    /// E IRQ  <z80 cycles> <new pc>
    /// E W27  <z80 cycles> <value>
    /// E W28  <z80 cycles> <value>      (FM key on/off)
    /// E W100 <z80 cycles> <value>      (ADPCM-A key on/off)
    /// E R04  <z80 cycles> <status>
    /// ```
    fn event(&mut self, kind: &str, clock: u64, value: u16) {
        const CAP: u32 = 20_000;
        if std::env::var_os("KOF98_SND_EVENTS").is_none() {
            return;
        }
        let n = self.event_count;
        self.event_count = n + 1;
        if n >= CAP {
            return;
        }
        // Video frame the event lands in, so the log lines up with MAME's `frame` counter.
        let frame = clock / (crate::bus::FRAME_CYCLES / Z80_CLOCK_DIVISOR);
        // For a register write through the helper at `$26AE`, `PUSH AF` is on top, so the caller's
        // return address is the next word.
        let caller = {
            let a = self.step_sp.wrapping_add(2) as usize;
            let lo = self.ram[a & 0x7FF] as u16;
            let hi = self.ram[(a + 1) & 0x7FF] as u16;
            lo | (hi << 8)
        };
        let from = {
            let a = self.step_sp.wrapping_add(4) as usize;
            let lo = self.ram[a & 0x7FF] as u16;
            let hi = self.ram[(a + 1) & 0x7FF] as u16;
            lo | (hi << 8)
        };
        eprintln!(
            "E {kind} {clock} {frame} {value:#04x} pc={:#06x} caller={caller:#06x} from={from:#06x}",
            self.step_pc
        );
    }
}

impl Z80Bus for Sound {
    fn read(&mut self, addr: u16) -> u8 {
        // The low half is the sound program itself (mirrored), the 2 KiB of RAM sits at $F800, and
        // everything between is a banked window into the program ROM. This was inverted for a while
        // (RAM low, ROM high), which made the Z80 execute zeroes and never touch a port.
        if addr < 0x8000 {
            self.reads += 1;
            let rom = self.rom();
            if rom.is_empty() {
                return 0;
            }
            return rom[(addr as usize) % rom.len()];
        }
        if addr >= 0xF800 {
            return self.ram[(addr as usize) & 0x7FF];
        }
        let window = if addr >= 0xF000 {
            0
        } else if addr >= 0xE000 {
            1
        } else if addr >= 0xC000 {
            2
        } else {
            3
        };
        let off = match self.rom_offset(window, addr) {
            Some(o) => o,
            None => return 0,
        };
        let rom = self.rom();
        rom.get(off).copied().unwrap_or(0)
    }

    fn write(&mut self, addr: u16, value: u8) {
        // Only $F800-$FFFF is writable; the rest is program ROM.
        if addr >= 0xF800 {
            // `KOF98_SND_EVENTS`: who initialises the channel structs at `$F9DB` (5 bytes each)?
            // `$1DB0` is the only symbolic reference in the ROM, so a write probe is the short way
            // to the routine that should load a song into them.
            if (0xF9DB..=0xF9FC).contains(&addr) && std::env::var_os("KOF98_SND_EVENTS").is_some() {
                let pc = self.step_pc;
                eprintln!("  [chw] ${addr:04x} = {value:#04x} pc=${pc:04x}");
            }
            // `KOF98_SND_EVENTS`: who turns the "a song is playing" flag on and off?
            if (addr == 0xFD0A || addr == 0xFD0B || addr == 0xFD12)
                && std::env::var_os("KOF98_SND_EVENTS").is_some()
            {
                let pc = self.step_pc;
                let frame = self.step_clock / (crate::bus::FRAME_CYCLES / Z80_CLOCK_DIVISOR);
                eprintln!("  [song] f{frame} ${addr:04x} = {value:#04x} pc=${pc:04x}");
            }
            if addr == 0xFD25 {
                self.fd25_writes += 1;
            }
            if addr == 0xFA1D {
                self.fa1d_writes += 1;
            }
            if addr == 0xFA1E || addr == 0xFA1F {
                self.fa1e_writes += 1;
            }
            self.ram[(addr as usize) & 0x7FF] = value;
        }
    }

    fn port_in(&mut self, port: u16) -> u8 {
        let low = (port as u8) & 0x0F;
        self.port_in_counts[low as usize] += 1;
        match low {
            0x00 => {
                self.z80.nmi_pending = false;
                self.nmi_pending = false;
                self.update_nmi();
                if std::env::var("KOF98_SND_TRACE").is_ok() {
                    eprintln!(
                        "  [snd] Z80 IN cmd = {:#04x} (pc {:#06x})",
                        self.command, self.z80.pc
                    );
                }
                self.command
            }
            0x04..=0x07 => {
                let status = self.ym.status(low, self.step_clock);
                let cyc = self.step_clock;
                self.event("R04", cyc, status as u16);
                // The YM2610 raises its IRQ on a timer expiry and the drivers run their main loop off
                // it (IM 1). Without this the driver waits in a `JR NC,self` loop for ever.
                if status & 0x80 != 0 {
                    self.z80.irq_pending = true;
                }
                status
            }
            0x08..=0x0B => {
                const UNIT: [u32; 4] = [0x800, 0x1000, 0x2000, 0x4000];
                let window = (port as u8 & 3) as usize;
                // The bank value is the *high byte of the port address* (`LD A,bank / IN A,(n)` puts
                // it in A, `IN r,(C)` in B); the Z80 hands it in `port`'s high byte. Reading it back
                // from `self.z80` is wrong here: the executing CPU is moved out into a local during
                // `step` (see `run`), so `self.z80` is a fresh dummy whose `port_high` is always 0.
                // That made every bank select write 0 and every `$8000-$FFFF` window read offset 0.
                self.banks[window] = ((port >> 8) as u32).wrapping_mul(UNIT[window]);
                0
            }
            _ => 0,
        }
    }

    fn port_out(&mut self, port: u16, value: u8) {
        let low = (port as u8) & 0x0F;
        self.port_out_counts[low as usize] += 1;
        // Port `$04` latches the YM register address. Recording the addresses (not the values) answers
        // "does the driver ever touch the FM operator registers" directly.
        if low == 0x04 {
            if self.last_ym_port == 4 {
                self.orphan_latch += 1;
            }
            self.addr_latch_hist[value as usize] += 1;
        }
        if (4..=7).contains(&low) {
            self.last_ym_port = low;
            if std::env::var_os("KOF98_YM_PORTS").is_some() {
                use std::sync::atomic::{AtomicU64, Ordering};
                static N: AtomicU64 = AtomicU64::new(0);
                let frame = self.step_clock / (crate::bus::FRAME_CYCLES / Z80_CLOCK_DIVISOR);
                let from = std::env::var("KOF98_YM_PORTS_FROM")
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                if frame >= from {
                    let n = N.fetch_add(1, Ordering::Relaxed);
                    if n < 120 {
                        eprintln!(
                            "  [port] f{frame} ${low:02x} = {value:#04x} pc=${:04x}",
                            self.step_pc
                        );
                    }
                }
            }
        }
        match low {
            0x00 => self.command = 0,
            0x04..=0x07 => {
                let bank = ((low >> 1) & 1) as usize;
                let reg = self.ym.latched_addr(bank);
                let cyc = self.step_clock;
                // Only the odd (data) ports write a register; the even ones latch the address.
                if low & 1 == 1 {
                    match (bank, reg) {
                        (0, 0x27) => self.event("W27", cyc, value as u16),
                        (0, 0x28) => self.event("W28", cyc, value as u16),
                        (1, 0x00) => self.event("W100", cyc, value as u16),
                        _ => {}
                    }
                }
                self.ym.write_with_rom(low, value, &self.samples)
            }
            0x08 => {
                self.nmi_enabled = (port as u8) & 0x10 == 0;
                self.update_nmi();
            }
            0x0C => {
                self.reply = value;
                if std::env::var("KOF98_SND_TRACE").is_ok() {
                    eprintln!(
                        "  [snd] Z80 OUT reply = {value:#04x} (pc {:#06x})",
                        self.z80.pc
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_rom_is_low_and_ram_is_at_f800() {
        // The layout that matters: ROM in the low half, 2 KiB of RAM at $F800-$FFFF, and the banked
        // windows in between. Having RAM low made the Z80 execute zeroes.
        let mut m1 = vec![0u8; 0x4000];
        m1[0] = 0xF3;
        m1[0x123] = 0x5A;
        let mut s = Sound::new(m1);
        assert_eq!(s.read(0x0000), 0xF3, "the low half is the program ROM");
        assert_eq!(s.read(0x0123), 0x5A);
        s.write(0x0123, 0x99);
        assert_eq!(s.read(0x0123), 0x5A, "ROM is not writable");
        s.write(0xF923, 0x77);
        assert_eq!(s.read(0xF923), 0x77, "RAM lives at $F800-$FFFF");
        assert_eq!(s.read(0xF800 | 0x123), 0x77, "2 KiB RAM is mirrored");
    }

    #[test]
    fn command_and_reply_latch() {
        let mut s = Sound::new(vec![0; 0x10000]);
        s.command(0x42);
        assert_eq!(s.port_in(0x00), 0x42);
        s.port_out(0x00, 0);
        assert_eq!(s.port_in(0x00), 0, "a port-0 write clears the command");
        s.port_out(0x0C, 0x99);
        assert_eq!(s.reply(), 0x99);
    }

    #[test]
    fn banking_uses_the_port_high_byte_and_the_rom_size() {
        // Distinct bytes, so a wrong window or bank cannot accidentally pass.
        let mut m1 = vec![0u8; 0x10000];
        for (i, b) in m1.iter_mut().enumerate() {
            *b = (i as u8) ^ ((i >> 8) as u8) ^ 0xA5;
        }
        let mut s = Sound::new(m1.clone());
        // `LD A,bank / IN A,(n)`: the bank is the high byte of the port *address*, which `port_in`
        // receives in the port argument. Port `$08` is the `$F000` (2 KiB) window (window 0), so
        // bank 1 selects offset `1 * 0x800`.
        let _ = s.port_in((1u16 << 8) | 0x08);
        assert_eq!(s.read(0xF000), m1[0x800]);
        // Bank `0x1E * 0x800` is masked by the file size.
        let _ = s.port_in((0x1Eu16 << 8) | 0x08);
        let off = (0x1E * 0x800) & (m1.len() - 1);
        assert_eq!(s.read(0xF000), m1[off]);
    }

    #[test]
    fn a_bank_select_executed_by_the_running_driver_takes_effect() {
        // The bug this pins: during `run` the Z80 is moved out of `self.z80` into a local, so a bank
        // select that read `self.z80.port_high` saw a fresh 0 and always chose bank 0. Reading the
        // *taken* bank in the same frame is what the real driver's song lookups rely on.
        // Program: `LD A,$01 / IN A,($08)` (bank 1 in the $F000 window), read $F000, store to RAM.
        let mut m1 = vec![0u8; 0x1000];
        m1[0x800] = 0x42; // bank 1 of the $F000 window; bank 0 would see the program bytes
        let prog = [
            0x3E, 0x01, 0xDB, 0x08, 0x3A, 0x00, 0xF0, 0x32, 0x00, 0xF8, 0x76,
        ];
        m1[..prog.len()].copy_from_slice(&prog);
        let mut s = Sound::new(m1);
        s.run(2_000);
        assert_eq!(
            s.ram_byte(0xF800),
            0x42,
            "the bank selected by IN A,($08) must be used by the same frame's read"
        );
    }

    #[test]
    fn a_command_raises_an_nmi_only_when_enabled() {
        let mut s = Sound::new(vec![0; 0x10000]);
        s.command(1);
        assert!(!s.z80.nmi_pending, "no NMI before the driver enables it");
        s.port_out(0x08, 0);
        s.command(2);
        assert!(s.z80.nmi_pending, "enabled, so a command wakes the driver");
    }

    #[test]
    fn the_driver_survives_dd_prefixed_register_opcodes() {
        // `DD 50` / `FD 32` are plain `LD D,B` / `LD (nn),A` on hardware: the prefix does not affect
        // them. The KOF '98 M1 uses both, and rejecting them used to stop the driver (last_error was
        // set), which is why this pins "the interpreter keeps running".
        let mut m1 = vec![0u8; 0x2000];
        m1[0] = 0xDD;
        m1[1] = 0x50;
        m1[2] = 0xFD;
        m1[3] = 0x32;
        m1[4] = 0x00;
        m1[5] = 0x40;
        m1[6] = 0x76; // HALT, so the run ends without an error
        let mut s = Sound::new(m1);
        s.z80.port_high = 0;
        let _ = s.port_in(0x0008);
        let _ = s.port_in(0x000C);
        s.z80.pc = 0xC000;
        s.run(400);
        assert!(
            s.last_error.is_none(),
            "DD/FD-prefixed register opcodes must execute, got {:?}",
            s.last_error
        );
    }
}

// The chip itself lives in `crate::ym2610`; this module keeps the Z80 side of the board that
// talks to it.
pub use crate::ym2610::Ym2610;
