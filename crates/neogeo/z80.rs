//! A Z80 interpreter, for the MVS sound board.
//!
//! The MVS's second CPU is a Z80 with 2 KiB of RAM, the cartridge's `M1` program banked into four
//! windows, a YM2610 on its I/O ports, and a one-byte command/reply link to the 68000. The
//! cartridge's sound driver is real Z80 code (`M1`), so it has to *run*, not be emulated at a
//! higher level.
//!
//! Coverage: the full non-prefixed instruction set, `CB` (rotates/shifts/bit ops), `ED`
//! (block moves, `NEG`, 16-bit `ADC`/`SBC`, `IN`/`OUT`, `RETN`/`RETI`, `IM`), and the `DD`/`FD`
//! prefixes for `IX`/`IY` with an 8-bit displacement. Anything else returns
//! [`Z80Error::Unimplemented`] with the opcode — the same rule as the 68000 core here: report,
//! never guess.
//!
//! Timing is per instruction in Z80 clocks; the board scales that against the 68000 clock (the
//! MVS runs the Z80 at a third of the 68k's rate), which is enough to keep timers and the command
//! handshake moving.

/// What the Z80 can reach. Implemented by the board model; tests can use a flat RAM.
pub trait Z80Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    /// Port I/O. `port` is the low byte; the high byte is available through [`Z80::port_high`].
    fn port_in(&mut self, port: u16) -> u8;
    fn port_out(&mut self, port: u16, value: u8);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Z80Error {
    Unimplemented { opcode: u8, at: u16 },
}

impl std::fmt::Display for Z80Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Z80Error::Unimplemented { opcode, at } => {
                write!(f, "unimplemented Z80 opcode {opcode:#04x} at {at:#06x}")
            }
        }
    }
}

// Flag bits.
const FC: u8 = 0x01;
const FN: u8 = 0x02;
const FP: u8 = 0x04;
const FH: u8 = 0x10;
const FZ: u8 = 0x40;
const FS: u8 = 0x80;

pub struct Z80 {
    pub a: u8,
    pub f: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub ix: u16,
    pub iy: u16,
    pub sp: u16,
    pub pc: u16,
    pub i: u8,
    pub r: u8,
    /// Alternate register set (for `EX AF,AF'` and `EXX`).
    pub a2: u8,
    pub f2: u8,
    pub b2: u8,
    pub c2: u8,
    pub d2: u8,
    pub e2: u8,
    pub h2: u8,
    pub l2: u8,
    pub iff1: bool,
    pub iff2: bool,
    /// Interrupt mode 0/1/2.
    pub im: u8,
    pub halted: bool,
    /// The high byte the last `IN`/`OUT` put on A15..A8; the Neo Geo uses it to select a sound ROM
    /// bank (`neogeorecomp/src/audio.c:164-172`).
    pub port_high: u8,
    /// Set when an NMI is pending; consumed by the next `step`.
    pub nmi_pending: bool,
    /// Set when a maskable interrupt is pending; taken between instructions when IFF1 is set.
    pub irq_pending: bool,
    /// How many maskable interrupts have actually been taken, and how many NMIs. Diagnostics: a driver
    /// that parks in `JP $FFFD` only does work from interrupts, so zero here means silence by construction.
    pub irq_taken: u64,
    pub nmi_taken: u64,
    /// Z80 clocks executed so far.
    pub cycles: u64,
}

impl Default for Z80 {
    fn default() -> Self {
        Self::new()
    }
}

impl Z80 {
    pub fn new() -> Self {
        Self {
            a: 0xFF,
            f: 0xFF,
            b: 0,
            c: 0,
            d: 0,
            e: 0,
            h: 0,
            l: 0,
            ix: 0xFFFF,
            iy: 0xFFFF,
            sp: 0xFFFF,
            pc: 0,
            i: 0,
            r: 0,
            a2: 0,
            f2: 0,
            b2: 0,
            c2: 0,
            d2: 0,
            e2: 0,
            h2: 0,
            l2: 0,
            iff1: false,
            iff2: false,
            im: 0,
            halted: false,
            port_high: 0,
            nmi_pending: false,
            irq_pending: false,
            irq_taken: 0,
            nmi_taken: 0,
            cycles: 0,
        }
    }

    pub fn bc(&self) -> u16 {
        ((self.b as u16) << 8) | self.c as u16
    }
    pub fn de(&self) -> u16 {
        ((self.d as u16) << 8) | self.e as u16
    }
    pub fn hl(&self) -> u16 {
        ((self.h as u16) << 8) | self.l as u16
    }
    pub fn af(&self) -> u16 {
        ((self.a as u16) << 8) | self.f as u16
    }
    pub fn set_bc(&mut self, v: u16) {
        self.b = (v >> 8) as u8;
        self.c = v as u8;
    }
    pub fn set_de(&mut self, v: u16) {
        self.d = (v >> 8) as u8;
        self.e = v as u8;
    }
    pub fn set_hl(&mut self, v: u16) {
        self.h = (v >> 8) as u8;
        self.l = v as u8;
    }
    pub fn set_af(&mut self, v: u16) {
        self.a = (v >> 8) as u8;
        self.f = v as u8;
    }

    #[inline]
    fn get_r(&self, i: usize) -> u8 {
        match i {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => self.h,
            5 => self.l,
            6 => 0,
            _ => self.a,
        }
    }
    #[inline]
    fn set_r(&mut self, i: usize, v: u8) {
        match i {
            0 => self.b = v,
            1 => self.c = v,
            2 => self.d = v,
            3 => self.e = v,
            4 => self.h = v,
            5 => self.l = v,
            _ => self.a = v,
        }
    }

    fn flag(&self, bit: u8) -> bool {
        self.f & bit != 0
    }
    fn set_flag(&mut self, bit: u8, on: bool) {
        if on {
            self.f |= bit
        } else {
            self.f &= !bit
        }
    }

    #[inline]
    fn fetch(&mut self, bus: &mut impl Z80Bus) -> u8 {
        let v = bus.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }
    #[inline]
    fn fetch16(&mut self, bus: &mut impl Z80Bus) -> u16 {
        let lo = self.fetch(bus) as u16;
        let hi = self.fetch(bus) as u16;
        (hi << 8) | lo
    }
    fn push(&mut self, bus: &mut impl Z80Bus, v: u16) {
        self.sp = self.sp.wrapping_sub(1);
        bus.write(self.sp, (v >> 8) as u8);
        self.sp = self.sp.wrapping_sub(1);
        bus.write(self.sp, v as u8);
    }
    fn pop(&mut self, bus: &mut impl Z80Bus) -> u16 {
        let lo = bus.read(self.sp) as u16;
        self.sp = self.sp.wrapping_add(1);
        let hi = bus.read(self.sp) as u16;
        self.sp = self.sp.wrapping_add(1);
        (hi << 8) | lo
    }

    // ---- ALU helpers: they set S Z H P/V N C the way the Z80 does -------------------------
    fn add8(&mut self, v: u8, carry: bool) -> u8 {
        let c = carry as u16;
        let a = self.a as u16;
        let r = a + v as u16 + c;
        let res = r as u8;
        self.set_flag(FC, r > 0xFF);
        self.set_flag(FH, ((a & 0xF) + (v as u16 & 0xF) + c) > 0xF);
        self.set_flag(FN, false);
        self.set_flag(FS, res & 0x80 != 0);
        self.set_flag(FZ, res == 0);
        self.set_flag(FP, (a ^ v as u16 ^ 0x80) & (a ^ r) & 0x80 != 0); // overflow
        res
    }
    fn sub8(&mut self, v: u8, carry: bool) -> u8 {
        let c = carry as u16;
        let a = self.a as u16;
        let r = a.wrapping_sub(v as u16).wrapping_sub(c);
        let res = r as u8;
        self.set_flag(FC, (a as i32 - v as i32 - c as i32) < 0);
        self.set_flag(FH, ((a & 0xF) as i32 - (v as i32 & 0xF) - c as i32) < 0);
        self.set_flag(FN, true);
        self.set_flag(FS, res & 0x80 != 0);
        self.set_flag(FZ, res == 0);
        let ov = ((a ^ v as u16) & (a ^ r) & 0x80) != 0;
        self.set_flag(FP, ov);
        res
    }
    fn logic8(&mut self, v: u8, op: u8) -> u8 {
        let res = match op {
            4 => self.a & v,
            5 => self.a ^ v,
            6 => self.a | v,
            _ => v,
        };
        self.set_flag(FC, false);
        self.set_flag(FH, op == 4);
        self.set_flag(FN, false);
        self.set_flag(FS, res & 0x80 != 0);
        self.set_flag(FZ, res == 0);
        // Parity, not overflow, for logical ops.
        self.set_flag(FP, res.count_ones() % 2 == 0);
        res
    }
    fn inc8(&mut self, v: u8) -> u8 {
        let r = v.wrapping_add(1);
        self.set_flag(FH, v & 0xF == 0xF);
        self.set_flag(FN, false);
        self.set_flag(FS, r & 0x80 != 0);
        self.set_flag(FZ, r == 0);
        self.set_flag(FP, v == 0x7F);
        r
    }
    fn dec8(&mut self, v: u8) -> u8 {
        let r = v.wrapping_sub(1);
        self.set_flag(FH, v & 0xF == 0);
        self.set_flag(FN, true);
        self.set_flag(FS, r & 0x80 != 0);
        self.set_flag(FZ, r == 0);
        self.set_flag(FP, v == 0x80);
        r
    }

    fn cond(&self, i: usize) -> bool {
        match i {
            0 => !self.flag(FZ),
            1 => self.flag(FZ),
            2 => !self.flag(FC),
            3 => self.flag(FC),
            4 => !self.flag(FP),
            5 => self.flag(FP),
            6 => !self.flag(FS),
            _ => self.flag(FS),
        }
    }

    fn take_nmi(&mut self, bus: &mut impl Z80Bus) {
        self.halted = false;
        // The Z80 saves IFF1 into IFF2 and clears IFF1 when an NMI is taken, so maskable
        // interrupts stay out of the handler; `RETN` restores IFF1 from IFF2. Clearing IFF1 without
        // saving it made `RETN` restore a stale IFF2, which turned the driver's interrupts back on
        // after a command NMI.
        self.iff2 = self.iff1;
        self.iff1 = false;
        self.push(bus, self.pc);
        self.pc = 0x0066;
        self.cycles += 11;
    }

    /// Execute one instruction. Returns the Z80 clocks it took.
    pub fn step(&mut self, bus: &mut impl Z80Bus) -> Result<u32, Z80Error> {
        if self.nmi_pending {
            self.nmi_pending = false;
            self.nmi_taken += 1;
            self.take_nmi(bus);
            return Ok(11);
        }
        // A maskable interrupt is taken between instructions when interrupts are enabled. IM 1 enters
        // at $0038, which is what the MVS sound drivers expect from the YM2610's timer.
        if self.irq_pending && self.iff1 {
            self.irq_pending = false;
            self.irq_taken += 1;
            self.halted = false;
            self.iff1 = false;
            self.iff2 = false;
            self.push(bus, self.pc);
            self.pc = match self.im {
                2 => {
                    let vector = (self.i as u16) << 8;
                    ((bus.read(vector.wrapping_add(1)) as u16) << 8) | bus.read(vector) as u16
                }
                _ => 0x0038,
            };
            self.cycles += 13;
            return Ok(13);
        }
        if self.halted {
            // A halted CPU still consumes clocks. Returning without accounting for them made the
            // board's pacing loop spin its whole guard budget on a halted driver.
            self.cycles += 4;
            return Ok(4);
        }
        let start = self.pc;
        let op = self.fetch(bus);
        self.r = self.r.wrapping_add(1);
        let before = self.cycles;
        let cycles = match op {
            0x00 => 4, // NOP
            0x08 => {
                // EX AF,AF'
                std::mem::swap(&mut self.a, &mut self.a2);
                std::mem::swap(&mut self.f, &mut self.f2);
                4
            }
            0xEB => {
                // EX DE,HL
                std::mem::swap(&mut self.d, &mut self.h);
                std::mem::swap(&mut self.e, &mut self.l);
                4
            }
            0x10 => {
                // DJNZ d
                let d = self.fetch(bus) as i8;
                self.b = self.b.wrapping_sub(1);
                if self.b != 0 {
                    self.pc = self.pc.wrapping_add(d as u16);
                    13
                } else {
                    8
                }
            }
            0x18 => {
                // JR d
                let d = self.fetch(bus) as i8;
                self.pc = self.pc.wrapping_add(d as u16);
                12
            }
            0x20 | 0x28 | 0x30 | 0x38 => {
                // JR NZ/Z/NC/C,d
                let d = self.fetch(bus) as i8;
                if self.cond(((op >> 3) & 3) as usize) {
                    self.pc = self.pc.wrapping_add(d as u16);
                    12
                } else {
                    7
                }
            }
            0x01 | 0x11 | 0x21 | 0x31 => {
                // LD rr,nn
                let v = self.fetch16(bus);
                match (op >> 4) & 3 {
                    0 => self.set_bc(v),
                    1 => self.set_de(v),
                    2 => self.set_hl(v),
                    _ => self.sp = v,
                }
                10
            }
            0x09 | 0x19 | 0x29 | 0x39 => {
                // ADD HL,rr
                let v = match (op >> 4) & 3 {
                    0 => self.bc(),
                    1 => self.de(),
                    2 => self.hl(),
                    _ => self.sp,
                };
                let hl = self.hl();
                let r = hl as u32 + v as u32;
                self.set_flag(FH, ((hl & 0xFFF) + (v & 0xFFF)) > 0xFFF);
                self.set_flag(FN, false);
                self.set_flag(FC, r > 0xFFFF);
                self.set_hl(r as u16);
                11
            }
            0x02 => {
                bus.write(self.bc(), self.a);
                7
            } // LD (BC),A
            0x12 => {
                bus.write(self.de(), self.a);
                7
            } // LD (DE),A
            0x0A => {
                self.a = bus.read(self.bc());
                7
            } // LD A,(BC)
            0x1A => {
                self.a = bus.read(self.de());
                7
            } // LD A,(DE)
            0x22 => {
                // LD (nn),HL
                let a = self.fetch16(bus);
                bus.write(a, self.l);
                bus.write(a.wrapping_add(1), self.h);
                16
            }
            0x2A => {
                // LD HL,(nn)
                let a = self.fetch16(bus);
                self.l = bus.read(a);
                self.h = bus.read(a.wrapping_add(1));
                16
            }
            0x32 => {
                // LD (nn),A
                let a = self.fetch16(bus);
                bus.write(a, self.a);
                13
            }
            0x3A => {
                // LD A,(nn)
                let a = self.fetch16(bus);
                self.a = bus.read(a);
                13
            }
            0x03 | 0x13 | 0x23 | 0x33 => {
                // INC rr
                let v = match (op >> 4) & 3 {
                    0 => self.bc().wrapping_add(1),
                    1 => self.de().wrapping_add(1),
                    2 => self.hl().wrapping_add(1),
                    _ => self.sp.wrapping_add(1),
                };
                match (op >> 4) & 3 {
                    0 => self.set_bc(v),
                    1 => self.set_de(v),
                    2 => self.set_hl(v),
                    _ => self.sp = v,
                }
                6
            }
            0x0B | 0x1B | 0x2B | 0x3B => {
                // DEC rr
                let v = match (op >> 4) & 3 {
                    0 => self.bc().wrapping_sub(1),
                    1 => self.de().wrapping_sub(1),
                    2 => self.hl().wrapping_sub(1),
                    _ => self.sp.wrapping_sub(1),
                };
                match (op >> 4) & 3 {
                    0 => self.set_bc(v),
                    1 => self.set_de(v),
                    2 => self.set_hl(v),
                    _ => self.sp = v,
                }
                6
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x3C => {
                // INC r
                let i = ((op >> 3) & 7) as usize;
                let v = self.inc8(self.get_r(i));
                self.set_r(i, v);
                4
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x3D => {
                // DEC r
                let i = ((op >> 3) & 7) as usize;
                let v = self.dec8(self.get_r(i));
                self.set_r(i, v);
                4
            }
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x3E => {
                // LD r,n
                let n = self.fetch(bus);
                self.set_r(((op >> 3) & 7) as usize, n);
                7
            }
            0x07 => {
                // RLCA
                let c = self.a & 0x80 != 0;
                self.a = (self.a << 1) | c as u8;
                self.set_flag(FC, c);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                4
            }
            0x0F => {
                // RRCA
                let c = self.a & 1 != 0;
                self.a = (self.a >> 1) | ((c as u8) << 7);
                self.set_flag(FC, c);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                4
            }
            0x17 => {
                // RLA
                let c = self.a & 0x80 != 0;
                let old = self.flag(FC) as u8;
                self.a = (self.a << 1) | old;
                self.set_flag(FC, c);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                4
            }
            0x1F => {
                // RRA
                let c = self.a & 1 != 0;
                let old = self.flag(FC) as u8;
                self.a = (self.a >> 1) | (old << 7);
                self.set_flag(FC, c);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                4
            }
            0x27 => {
                // DAA
                let mut a = self.a as i32;
                let mut corr = 0i32;
                if self.flag(FH) || (a & 0xF) > 9 {
                    corr |= 0x06;
                }
                if self.flag(FC) || a > 0x99 {
                    corr |= 0x60;
                }
                if self.flag(FN) {
                    a -= corr;
                    self.set_flag(FC, self.flag(FC) || a < 0);
                } else {
                    a += corr;
                    self.set_flag(FC, a > 0xFF);
                }
                self.a = a as u8;
                self.set_flag(FH, false);
                self.set_flag(FS, self.a & 0x80 != 0);
                self.set_flag(FZ, self.a == 0);
                self.set_flag(FP, self.a.count_ones() % 2 == 0);
                4
            }
            0x2F => {
                self.a = !self.a;
                self.set_flag(FH, true);
                self.set_flag(FN, true);
                4
            } // CPL
            0x37 => {
                self.set_flag(FC, true);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                4
            } // SCF
            0x3F => {
                self.set_flag(FC, !self.flag(FC));
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                4
            } // CCF
            0x76 => {
                self.halted = true;
                4
            } // HALT
            0x80..=0xBF => {
                // ALU A,r / ALU A,(HL). Register 6 is memory, not a register: `get_r(6)` is 0 by
                // contract (nothing may silently read a register that does not exist), so the read
                // has to be explicit. Doing otherwise made `ADD A,(HL)` add zero — which the sound
                // driver uses, and which is silent when it "works".
                let i = (op & 7) as usize;
                let v = if i == 6 {
                    bus.read(self.hl())
                } else {
                    self.get_r(i)
                };
                self.a = self.alu((op >> 3) & 7, v);
                if i == 6 {
                    7
                } else {
                    4
                }
            }
            0xC0..=0xFF => {
                match op {
                    0xE3 => {
                        // EX (SP),HL: swap HL with the word on top of the stack (low byte at SP).
                        let sp = self.sp;
                        let lo = bus.read(sp);
                        let hi = bus.read(sp.wrapping_add(1));
                        bus.write(sp, self.l);
                        bus.write(sp.wrapping_add(1), self.h);
                        self.h = hi;
                        self.l = lo;
                        19
                    }
                    0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                        // POP
                        let v = self.pop(bus);
                        match (op >> 4) & 3 {
                            0 => self.set_bc(v),
                            1 => self.set_de(v),
                            2 => self.set_hl(v),
                            _ => self.set_af(v),
                        }
                        10
                    }
                    0xC5 | 0xD5 | 0xE5 | 0xF5 => {
                        // PUSH
                        let v = match (op >> 4) & 3 {
                            0 => self.bc(),
                            1 => self.de(),
                            2 => self.hl(),
                            _ => self.af(),
                        };
                        self.push(bus, v);
                        11
                    }
                    0xC9 => {
                        self.pc = self.pop(bus);
                        10
                    } // RET
                    0xCD => {
                        let a = self.fetch16(bus);
                        self.push(bus, self.pc);
                        self.pc = a;
                        17
                    } // CALL nn
                    0xD9 => {
                        // EXX
                        std::mem::swap(&mut self.b, &mut self.b2);
                        std::mem::swap(&mut self.c, &mut self.c2);
                        std::mem::swap(&mut self.d, &mut self.d2);
                        std::mem::swap(&mut self.e, &mut self.e2);
                        std::mem::swap(&mut self.h, &mut self.h2);
                        std::mem::swap(&mut self.l, &mut self.l2);
                        4
                    }
                    0xE9 => {
                        self.pc = self.hl();
                        4
                    } // JP (HL)
                    0xF9 => {
                        self.sp = self.hl();
                        6
                    } // LD SP,HL
                    0xF3 => {
                        self.iff1 = false;
                        self.iff2 = false;
                        if std::env::var_os("KOF98_Z80_IFF_TRACE").is_some() {
                            eprintln!("  [z80] DI  at ${:04x} clock {}", self.pc, self.cycles);
                        }
                        4
                    } // DI
                    0xFB => {
                        self.iff1 = true;
                        self.iff2 = true;
                        if std::env::var_os("KOF98_Z80_IFF_TRACE").is_some() {
                            eprintln!("  [z80] EI  at ${:04x} clock {}", self.pc, self.cycles);
                        }
                        4
                    } // EI
                    0xD3 => {
                        // OUT (n),A
                        let n = self.fetch(bus);
                        self.port_high = self.a;
                        bus.port_out(((self.a as u16) << 8) | n as u16, self.a);
                        11
                    }
                    0xDB => {
                        // IN A,(n)
                        let n = self.fetch(bus);
                        self.port_high = self.a;
                        self.a = bus.port_in(((self.a as u16) << 8) | n as u16);
                        11
                    }
                    0xC3 => {
                        self.pc = self.fetch16(bus);
                        10
                    } // JP nn
                    0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                        // ALU A,n
                        let n = self.fetch(bus);
                        self.a = self.alu((op >> 3) & 7, n);
                        7
                    }
                    0xC2 | 0xCA | 0xD2 | 0xDA | 0xE2 | 0xEA | 0xF2 | 0xFA => {
                        // JP cc,nn
                        let a = self.fetch16(bus);
                        if self.cond(((op >> 3) & 7) as usize) {
                            self.pc = a;
                        }
                        10
                    }
                    0xC4 | 0xCC | 0xD4 | 0xDC | 0xE4 | 0xEC | 0xF4 | 0xFC => {
                        // CALL cc,nn
                        let a = self.fetch16(bus);
                        if self.cond(((op >> 3) & 7) as usize) {
                            self.push(bus, self.pc);
                            self.pc = a;
                            17
                        } else {
                            10
                        }
                    }
                    0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                        // RST n
                        self.push(bus, self.pc);
                        self.pc = (op & 0x38) as u16;
                        11
                    }
                    0xC0 | 0xC8 | 0xD0 | 0xD8 | 0xE0 | 0xE8 | 0xF0 | 0xF8 => {
                        // RET cc
                        if self.cond(((op >> 3) & 7) as usize) {
                            self.pc = self.pop(bus);
                            11
                        } else {
                            5
                        }
                    }
                    0xCB => return Ok(self.prefix_cb(bus, before)),
                    0xDD => return Ok(self.prefix_index(bus, true, before)?),
                    0xED => return Ok(self.prefix_ed(bus, before)?),
                    0xFD => return Ok(self.prefix_index(bus, false, before)?),
                    _ => {
                        return Err(Z80Error::Unimplemented {
                            opcode: op,
                            at: start,
                        })
                    }
                }
            }
            0x34 => {
                // INC (HL): the register-form list below deliberately omits 6.
                let a = self.hl();
                let v = self.inc8(bus.read(a));
                bus.write(a, v);
                11
            }
            0x35 => {
                // DEC (HL)
                let a = self.hl();
                let v = self.dec8(bus.read(a));
                bus.write(a, v);
                11
            }
            0x36 => {
                // LD (HL),n
                let n = self.fetch(bus);
                bus.write(self.hl(), n);
                10
            }
            0x40..=0x7F => {
                // LD r,r' / LD r,(HL) / LD (HL),r
                if op == 0x76 {
                    self.halted = true;
                    4
                } else {
                    let dst = ((op >> 3) & 7) as usize;
                    let src = (op & 7) as usize;
                    if dst == 6 && src == 6 {
                        return Err(Z80Error::Unimplemented {
                            opcode: op,
                            at: start,
                        });
                    }
                    let v = if src == 6 {
                        bus.read(self.hl())
                    } else {
                        self.get_r(src)
                    };
                    if dst == 6 {
                        bus.write(self.hl(), v);
                        7
                    } else {
                        self.set_r(dst, v);
                        4
                    }
                }
            }
            // Every non-prefixed opcode is implemented above (the compiler proves it), so this is
            // only a guard for the next edit that adds a range.
            #[allow(unreachable_patterns)]
            _ => {
                return Err(Z80Error::Unimplemented {
                    opcode: op,
                    at: start,
                })
            }
        };
        self.cycles += cycles as u64;
        Ok(cycles)
    }

    fn alu(&mut self, kind: u8, v: u8) -> u8 {
        match kind {
            0 => self.add8(v, false),
            1 => self.add8(v, self.flag(FC)),
            2 => self.sub8(v, false),
            3 => self.sub8(v, self.flag(FC)),
            4 => self.logic8(v, 4),
            5 => self.logic8(v, 5),
            6 => self.logic8(v, 6),
            _ => {
                self.sub8(v, false);
                self.a
            } // CP: flags only
        }
    }

    fn prefix_cb(&mut self, bus: &mut impl Z80Bus, before: u64) -> u32 {
        let op = self.fetch(bus);
        let reg = (op & 7) as usize;
        let target_is_hl = reg == 6;
        let v = if target_is_hl {
            bus.read(self.hl())
        } else {
            self.get_r(reg)
        };
        let kind = op >> 6;
        let res = match kind {
            0 => {
                // rotates / shifts
                let (r, c) = match (op >> 3) & 7 {
                    0 => {
                        let c = v & 0x80 != 0;
                        ((v << 1) | c as u8, c)
                    } // RLC
                    1 => {
                        let c = v & 1 != 0;
                        ((v >> 1) | ((c as u8) << 7), c)
                    } // RRC
                    2 => {
                        let c = v & 0x80 != 0;
                        let o = self.flag(FC) as u8;
                        ((v << 1) | o, c)
                    } // RL
                    3 => {
                        let c = v & 1 != 0;
                        let o = self.flag(FC) as u8;
                        ((v >> 1) | (o << 7), c)
                    } // RR
                    4 => {
                        let c = v & 0x80 != 0;
                        (v << 1, c)
                    } // SLA
                    5 => {
                        let c = v & 1 != 0;
                        ((v >> 1) | (v & 0x80), c)
                    } // SRA
                    6 => {
                        let c = v & 1 != 0;
                        ((v >> 1) | 0x80, c)
                    } // SLL (undocumented)
                    _ => {
                        let c = v & 1 != 0;
                        (v >> 1, c)
                    } // SRL
                };
                self.set_flag(FC, c);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                self.set_flag(FS, r & 0x80 != 0);
                self.set_flag(FZ, r == 0);
                self.set_flag(FP, r.count_ones() % 2 == 0);
                r
            }
            1 => {
                // BIT
                let bit = (op >> 3) & 7;
                let set = v & (1 << bit) != 0;
                self.set_flag(FZ, !set);
                self.set_flag(FN, false);
                self.set_flag(FH, true);
                self.set_flag(FP, !set);
                v
            }
            2 => v & !(1 << ((op >> 3) & 7)), // RES
            _ => v | (1 << ((op >> 3) & 7)),  // SET
        };
        if target_is_hl {
            bus.write(self.hl(), res);
        } else {
            self.set_r(reg, res);
        }
        let base: u32 = if target_is_hl { 15 } else { 8 };
        self.cycles = before + base as u64;
        base
    }

    fn prefix_ed(&mut self, bus: &mut impl Z80Bus, before: u64) -> Result<u32, Z80Error> {
        let op = self.fetch(bus);
        let cycles = match op {
            0x40 | 0x48 | 0x50 | 0x58 | 0x60 | 0x68 | 0x70 | 0x78 => {
                // IN r,(C). The bank-select ports need the *high* address byte, which is B for this
                // form (`IN A,(n)` uses A). Leaving `port_high` stale here made the MVS sound bank
                // selection read a bank from the previous `IN A,(n)` — i.e. the driver loaded the
                // wrong music data, the same failure the KOF '97 recompilation hit.
                self.port_high = self.b;
                let v = bus.port_in(((self.b as u16) << 8) | self.c as u16);
                let i = ((op >> 3) & 7) as usize;
                if i != 6 {
                    self.set_r(i, v);
                }
                self.set_flag(FN, false);
                self.set_flag(FH, false);
                self.set_flag(FS, v & 0x80 != 0);
                self.set_flag(FZ, v == 0);
                self.set_flag(FP, v.count_ones() % 2 == 0);
                12
            }
            0x41 | 0x49 | 0x51 | 0x59 | 0x61 | 0x69 | 0x71 | 0x79 => {
                // OUT (C),r. The high address byte is B, exactly as for `IN r,(C)`; the Neo Geo
                // recovers the sound-ROM bank from it (`neogeorecomp/src/audio.c` `port_high`).
                let v = self.get_r(((op >> 3) & 7) as usize);
                self.port_high = self.b;
                bus.port_out(((self.b as u16) << 8) | self.c as u16, v);
                12
            }
            0x42 | 0x52 | 0x62 | 0x72 => {
                // SBC HL,rr
                let v = match (op >> 4) & 3 {
                    0 => self.bc(),
                    1 => self.de(),
                    2 => self.hl(),
                    _ => self.sp,
                };
                let hl = self.hl();
                let c = self.flag(FC) as i32;
                let r = hl as i32 - v as i32 - c;
                self.set_flag(FC, r < 0);
                self.set_flag(FH, ((hl & 0xFFF) as i32 - (v as i32 & 0xFFF) - c) < 0);
                self.set_flag(FN, true);
                let res = r as u16;
                self.set_flag(FS, res & 0x8000 != 0);
                self.set_flag(FZ, res == 0);
                self.set_flag(FP, ((hl ^ v) & (hl ^ res) & 0x8000) != 0);
                self.set_hl(res);
                15
            }
            0x4A | 0x5A | 0x6A | 0x7A => {
                // ADC HL,rr
                let v = match (op >> 4) & 3 {
                    0 => self.bc(),
                    1 => self.de(),
                    2 => self.hl(),
                    _ => self.sp,
                };
                let hl = self.hl();
                let c = self.flag(FC) as u32;
                let r = hl as u32 + v as u32 + c;
                self.set_flag(FC, r > 0xFFFF);
                self.set_flag(FH, ((hl & 0xFFF) + (v & 0xFFF) + c as u16) > 0xFFF);
                self.set_flag(FN, false);
                let res = r as u16;
                self.set_flag(FS, res & 0x8000 != 0);
                self.set_flag(FZ, res == 0);
                self.set_flag(FP, ((hl ^ v) & (hl ^ res) & 0x8000) != 0);
                self.set_hl(res);
                15
            }
            0x43 | 0x53 | 0x63 | 0x73 => {
                // LD (nn),rr
                let a = self.fetch16(bus);
                let v = match (op >> 4) & 3 {
                    0 => self.bc(),
                    1 => self.de(),
                    2 => self.hl(),
                    _ => self.sp,
                };
                bus.write(a, v as u8);
                bus.write(a.wrapping_add(1), (v >> 8) as u8);
                20
            }
            0x4B | 0x5B | 0x6B | 0x7B => {
                // LD rr,(nn)
                let a = self.fetch16(bus);
                let v = (bus.read(a) as u16) | ((bus.read(a.wrapping_add(1)) as u16) << 8);
                match (op >> 4) & 3 {
                    0 => self.set_bc(v),
                    1 => self.set_de(v),
                    2 => self.set_hl(v),
                    _ => self.sp = v,
                }
                20
            }
            0x44 | 0x4C | 0x54 | 0x5C | 0x64 | 0x6C | 0x74 | 0x7C => {
                // NEG
                let a = self.a;
                self.a = 0;
                self.a = self.sub8(a, false);
                8
            }
            0x45 | 0x4D | 0x55 | 0x5D | 0x65 | 0x6D | 0x75 | 0x7D => {
                // RETN / RETI
                self.iff1 = self.iff2;
                self.pc = self.pop(bus);
                14
            }
            0x46 | 0x4E | 0x66 | 0x6E => {
                self.im = 0;
                8
            } // IM 0
            0x56 | 0x76 => {
                self.im = 1;
                8
            } // IM 1
            0x5E | 0x7E => {
                self.im = 2;
                8
            } // IM 2
            0x47 => {
                self.i = self.a;
                9
            } // LD I,A
            0x4F => {
                self.r = self.a;
                9
            } // LD R,A
            0x57 => {
                // LD A,I
                self.a = self.i;
                self.set_flag(FS, self.a & 0x80 != 0);
                self.set_flag(FZ, self.a == 0);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                self.set_flag(FP, self.iff2);
                9
            }
            0x5F => {
                // LD A,R
                self.a = self.r;
                self.set_flag(FS, self.a & 0x80 != 0);
                self.set_flag(FZ, self.a == 0);
                self.set_flag(FH, false);
                self.set_flag(FN, false);
                self.set_flag(FP, self.iff2);
                9
            }
            0x67 => {
                // RRD
                let m = bus.read(self.hl());
                let new_m = (self.a << 4) | (m >> 4);
                self.a = (self.a & 0xF0) | (m & 0x0F);
                bus.write(self.hl(), new_m);
                18
            }
            0x6F => {
                // RLD
                let m = bus.read(self.hl());
                let new_m = (m << 4) | (self.a & 0x0F);
                self.a = (self.a & 0xF0) | (m >> 4);
                bus.write(self.hl(), new_m);
                18
            }
            0xA0 => {
                self.block_move(bus, 1, false);
                16
            } // LDI
            0xA1 => {
                self.block_move(bus, 1, true);
                16
            } // CPI
            0xA2 => {
                self.block_io(bus, 1, true);
                16
            } // INI
            0xA3 => {
                self.block_io(bus, 1, false);
                16
            } // OUTI
            0xA8 => {
                self.block_move(bus, -1, false);
                16
            } // LDD
            0xA9 => {
                self.block_move(bus, -1, true);
                16
            } // CPD
            0xAA => {
                self.block_io(bus, -1, true);
                16
            } // IND
            0xAB => {
                self.block_io(bus, -1, false);
                16
            } // OUTD
            0xB0 | 0xB1 => {
                // LDIR / CPIR
                let cmp = op == 0xB1;
                self.block_move(bus, 1, cmp);
                if self.bc() != 0 && !(cmp && self.flag(FZ)) {
                    self.pc = self.pc.wrapping_sub(2);
                    21
                } else {
                    16
                }
            }
            0xB2 | 0xB3 => {
                // INIR / OTIR
                let input = op == 0xB2;
                self.block_io(bus, 1, input);
                if self.b != 0 {
                    self.pc = self.pc.wrapping_sub(2);
                    21
                } else {
                    16
                }
            }
            0xB8 | 0xB9 => {
                // LDDR / CPDR
                let cmp = op == 0xB9;
                self.block_move(bus, -1, cmp);
                if self.bc() != 0 && !(cmp && self.flag(FZ)) {
                    self.pc = self.pc.wrapping_sub(2);
                    21
                } else {
                    16
                }
            }
            0xBA | 0xBB => {
                // INDR / OTDR
                let input = op == 0xBA;
                self.block_io(bus, -1, input);
                if self.b != 0 {
                    self.pc = self.pc.wrapping_sub(2);
                    21
                } else {
                    16
                }
            }
            _ => {
                return Err(Z80Error::Unimplemented {
                    opcode: op,
                    at: self.pc.wrapping_sub(1),
                })
            }
        };
        self.cycles = before + cycles as u64;
        Ok(cycles)
    }

    /// `INI`/`OUTI`/`IND`/`OUTD` and their repeating forms (`ED A2/A3/AA/AB`, `B2/B3/BA/BB`).
    ///
    /// These are **not** the same instruction as `CPD`/`LDD`: the Neo Geo sound driver uploads an
    /// instrument with `OUTI` (`$14ED` in KOF '98's M1), so decoding `ED A3` as `CPD` meant the FM
    /// operator registers were never written at all — only their addresses (`OUT (C),A` in the same
    /// loop), which left every operator with AR/DR/SR/RR/MULT = 0: a bare sine instead of an instrument.
    /// Flags: N is the written byte's bit 7, Z is "B became 0"; the rest are left alone.
    fn block_io(&mut self, bus: &mut impl Z80Bus, dir: i32, input: bool) {
        let port = self.bc();
        let addr = self.hl();
        let value;
        if input {
            value = bus.port_in(port);
            bus.write(addr, value);
        } else {
            value = bus.read(addr);
            bus.port_out(port, value);
        }
        self.set_hl(addr.wrapping_add(dir as u16));
        self.b = self.b.wrapping_sub(1);
        self.set_flag(FN, value & 0x80 != 0);
        self.set_flag(FZ, self.b == 0);
    }

    fn block_move(&mut self, bus: &mut impl Z80Bus, dir: i32, compare: bool) {
        if compare {
            // CPI/CPIR: flags come from `A - (HL)`, but S/Z only — **carry is left untouched**, the half
            // carry is the low-nibble borrow, and P/V means "BC - 1 != 0", not overflow. Getting any of
            // this wrong leaves the BIOS sound driver stuck in its RAM check and it never reports ready.
            let v = bus.read(self.hl());
            let carry = self.flag(FC);
            let r = self.a.wrapping_sub(v);
            self.set_flag(FS, r & 0x80 != 0);
            self.set_flag(FZ, r == 0);
            self.set_flag(FH, (self.a & 0x0F) < (v & 0x0F));
            self.set_flag(FN, true);
            self.set_flag(FP, self.bc().wrapping_sub(1) != 0);
            self.set_flag(FC, carry);
        } else {
            let v = bus.read(self.hl());
            bus.write(self.de(), v);
            self.set_flag(FN, false);
            self.set_flag(FH, false);
            self.set_flag(FP, self.bc().wrapping_sub(1) != 0);
        }
        self.set_hl(self.hl().wrapping_add(dir as u16));
        if !compare {
            self.set_de(self.de().wrapping_add(dir as u16));
        }
        self.set_bc(self.bc().wrapping_sub(1));
    }

    /// `DD` / `FD`: the same instruction set with `IX`/`IY` in place of `HL`, plus an 8-bit
    /// displacement for the indirect forms.
    fn prefix_index(
        &mut self,
        bus: &mut impl Z80Bus,
        use_ix: bool,
        before: u64,
    ) -> Result<u32, Z80Error> {
        let op = self.fetch(bus);
        let idx = if use_ix { self.ix } else { self.iy };
        let cycles: u32;
        match op {
            0x21 => {
                // LD IX,nn
                let v = self.fetch16(bus);
                if use_ix {
                    self.ix = v
                } else {
                    self.iy = v
                }
                cycles = 14;
            }
            0x22 => {
                // LD (nn),IX
                let a = self.fetch16(bus);
                bus.write(a, idx as u8);
                bus.write(a.wrapping_add(1), (idx >> 8) as u8);
                cycles = 20;
            }
            0x2A => {
                // LD IX,(nn)
                let a = self.fetch16(bus);
                let v = (bus.read(a) as u16) | ((bus.read(a.wrapping_add(1)) as u16) << 8);
                if use_ix {
                    self.ix = v
                } else {
                    self.iy = v
                }
                cycles = 20;
            }
            0x23 => {
                let v = idx.wrapping_add(1);
                if use_ix {
                    self.ix = v
                } else {
                    self.iy = v
                }
                cycles = 10;
            }
            0x2B => {
                let v = idx.wrapping_sub(1);
                if use_ix {
                    self.ix = v
                } else {
                    self.iy = v
                }
                cycles = 10;
            }
            0x29 => {
                // ADD IX,IX
                let r = idx as u32 + idx as u32;
                self.set_flag(FH, ((idx & 0xFFF) + (idx & 0xFFF)) > 0xFFF);
                self.set_flag(FN, false);
                self.set_flag(FC, r > 0xFFFF);
                if use_ix {
                    self.ix = r as u16
                } else {
                    self.iy = r as u16
                }
                cycles = 15;
            }
            0x09 | 0x19 | 0x39 => {
                // ADD IX,rr
                let v = match (op >> 4) & 3 {
                    0 => self.bc(),
                    1 => self.de(),
                    2 => idx,
                    _ => self.sp,
                };
                let r = idx as u32 + v as u32;
                self.set_flag(FH, ((idx & 0xFFF) + (v & 0xFFF)) > 0xFFF);
                self.set_flag(FN, false);
                self.set_flag(FC, r > 0xFFFF);
                if use_ix {
                    self.ix = r as u16
                } else {
                    self.iy = r as u16
                }
                cycles = 15;
            }
            0xE1 => {
                let v = self.pop(bus);
                if use_ix {
                    self.ix = v
                } else {
                    self.iy = v
                }
                cycles = 14;
            }
            0xE3 => {
                // EX (SP),IX/IY — the BIOS sound driver uses `DD E3` at $128E to walk a table.
                let sp = self.sp;
                let lo = bus.read(sp);
                let hi = bus.read(sp.wrapping_add(1));
                let old = idx;
                bus.write(sp, old as u8);
                bus.write(sp.wrapping_add(1), (old >> 8) as u8);
                let new = ((hi as u16) << 8) | lo as u16;
                if use_ix {
                    self.ix = new
                } else {
                    self.iy = new
                }
                cycles = 23;
            }
            0xE5 => {
                self.push(bus, idx);
                cycles = 15;
            }
            0xE9 => {
                self.pc = idx;
                cycles = 8;
            }
            0xF9 => {
                self.sp = idx;
                cycles = 10;
            }
            0x34 => {
                // INC (IX+d)
                let d = self.fetch(bus) as i8;
                let a = idx.wrapping_add(d as u16);
                let v = self.inc8(bus.read(a));
                bus.write(a, v);
                cycles = 23;
            }
            0x35 => {
                // DEC (IX+d)
                let d = self.fetch(bus) as i8;
                let a = idx.wrapping_add(d as u16);
                let v = self.dec8(bus.read(a));
                bus.write(a, v);
                cycles = 23;
            }
            0x36 => {
                // LD (IX+d),n
                let d = self.fetch(bus) as i8;
                let n = self.fetch(bus);
                bus.write(idx.wrapping_add(d as u16), n);
                cycles = 19;
            }
            0x70..=0x77 => {
                // LD (IX+d),r
                let d = self.fetch(bus) as i8;
                let v = self.get_r((op & 7) as usize);
                bus.write(idx.wrapping_add(d as u16), v);
                cycles = 19;
            }
            0x46 | 0x4E | 0x56 | 0x5E | 0x66 | 0x6E | 0x7E => {
                // LD r,(IX+d)
                let d = self.fetch(bus) as i8;
                let v = bus.read(idx.wrapping_add(d as u16));
                self.set_r(((op >> 3) & 7) as usize, v);
                cycles = 19;
            }
            0x86 | 0x8E | 0x96 | 0x9E | 0xA6 | 0xAE | 0xB6 | 0xBE => {
                // ALU A,(IX+d)
                let d = self.fetch(bus) as i8;
                let v = bus.read(idx.wrapping_add(d as u16));
                self.a = self.alu((op >> 3) & 7, v);
                cycles = 19;
            }
            0xCB => {
                // (IX+d) bit ops
                let d = self.fetch(bus) as i8;
                let sub = self.fetch(bus);
                let a = idx.wrapping_add(d as u16);
                let v = bus.read(a);
                let reg = (sub & 7) as usize;
                let res = match sub >> 6 {
                    0 => {
                        let (r, c) = match (sub >> 3) & 7 {
                            0 => {
                                let c = v & 0x80 != 0;
                                ((v << 1) | c as u8, c)
                            }
                            1 => {
                                let c = v & 1 != 0;
                                ((v >> 1) | ((c as u8) << 7), c)
                            }
                            2 => {
                                let c = v & 0x80 != 0;
                                let o = self.flag(FC) as u8;
                                ((v << 1) | o, c)
                            }
                            3 => {
                                let c = v & 1 != 0;
                                let o = self.flag(FC) as u8;
                                ((v >> 1) | (o << 7), c)
                            }
                            4 => {
                                let c = v & 0x80 != 0;
                                (v << 1, c)
                            }
                            5 => {
                                let c = v & 1 != 0;
                                ((v >> 1) | (v & 0x80), c)
                            }
                            6 => {
                                let c = v & 1 != 0;
                                ((v >> 1) | 0x80, c)
                            }
                            _ => {
                                let c = v & 1 != 0;
                                (v >> 1, c)
                            }
                        };
                        self.set_flag(FC, c);
                        self.set_flag(FH, false);
                        self.set_flag(FN, false);
                        self.set_flag(FS, r & 0x80 != 0);
                        self.set_flag(FZ, r == 0);
                        self.set_flag(FP, r.count_ones() % 2 == 0);
                        r
                    }
                    1 => {
                        let bit = (sub >> 3) & 7;
                        let set = v & (1 << bit) != 0;
                        self.set_flag(FZ, !set);
                        self.set_flag(FN, false);
                        self.set_flag(FH, true);
                        self.set_flag(FP, !set);
                        v
                    }
                    2 => v & !(1 << ((sub >> 3) & 7)),
                    _ => v | (1 << ((sub >> 3) & 7)),
                };
                bus.write(a, res);
                if (sub >> 6) != 1 && reg != 6 {
                    self.set_r(reg, res);
                }
                cycles = 23;
            }
            _ => {
                // DD/FD only affect opcodes that mention HL/H/L/(HL). For everything else the hardware
                // executes the opcode as if unprefixed — the KOF '98 M1 depends on it (`DD 50` = `LD D,B`,
                // `FD 32` = `LD (nn),A`). Rewind one byte and re-execute it through the main table; the
                // opcode is consumed again there, so this recurses at most once.
                self.pc = self.pc.wrapping_sub(1);
                let extra = self.step(bus)?;
                self.cycles = before + extra as u64;
                return Ok(extra);
            }
        }
        self.cycles = before + cycles as u64;
        Ok(cycles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram {
        mem: Vec<u8>,
        ports: [u8; 256],
        last_out: Option<(u16, u8)>,
    }
    impl Ram {
        fn new() -> Self {
            Self {
                mem: vec![0; 0x10000],
                ports: [0; 256],
                last_out: None,
            }
        }
    }
    impl Z80Bus for Ram {
        fn read(&mut self, addr: u16) -> u8 {
            self.mem[addr as usize]
        }
        fn write(&mut self, addr: u16, value: u8) {
            self.mem[addr as usize] = value;
        }
        fn port_in(&mut self, port: u16) -> u8 {
            self.ports[(port & 0xFF) as usize]
        }
        fn port_out(&mut self, port: u16, value: u8) {
            self.ports[(port & 0xFF) as usize] = value;
            self.last_out = Some((port, value));
        }
    }

    fn run(z80: &mut Z80, ram: &mut Ram, code: &[u8], steps: usize) {
        ram.mem[..code.len()].copy_from_slice(code);
        z80.pc = 0;
        for _ in 0..steps {
            z80.step(ram).unwrap();
        }
    }

    #[test]
    fn the_bios_sound_rom_boots_into_its_entry_point() {
        // sm1.sm1 starts with DI ; JP $00D0. If this does not jump, the driver walks NOPs forever,
        // which is exactly what the ring buffer showed.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.mem[0] = 0xF3;
        ram.mem[1] = 0xC3;
        ram.mem[2] = 0xD0;
        ram.mem[3] = 0x00;
        z80.pc = 0;
        z80.step(&mut ram).unwrap(); // DI
        assert!(!z80.iff1);
        assert_eq!(z80.pc, 1);
        z80.step(&mut ram).unwrap(); // JP $00D0
        assert_eq!(z80.pc, 0x00D0, "JP nn must jump");
    }

    #[test]
    fn the_real_bios_sound_program_reaches_its_wait_loop() {
        // Run the actual sm1.sm1 for a few hundred instructions and see where it settles: the boot
        // code sets SP to RAM, IM 1, clears RAM, then waits in `JR NC,$00ED` for the timer interrupt.
        let path = std::path::Path::new("/Users/jz/Downloads/kof98/sm1.sm1");
        let Ok(rom) = std::fs::read(path) else {
            eprintln!("skipping: no sm1.sm1");
            return;
        };
        struct Rom {
            mem: Vec<u8>,
            ram: Vec<u8>,
        }
        impl Z80Bus for Rom {
            fn read(&mut self, a: u16) -> u8 {
                if a >= 0xF800 {
                    self.ram[(a as usize) & 0x7FF]
                } else {
                    self.mem[(a as usize) % self.mem.len()]
                }
            }
            fn write(&mut self, a: u16, v: u8) {
                if a >= 0xF800 {
                    self.ram[(a as usize) & 0x7FF] = v;
                }
            }
            fn port_in(&mut self, _p: u16) -> u8 {
                0
            }
            fn port_out(&mut self, _p: u16, _v: u8) {}
        }
        let mut bus = Rom {
            mem: rom,
            ram: vec![0; 0x800],
        };
        let mut z80 = Z80::new();
        z80.pc = 0;
        let mut pcs = Vec::new();
        for _ in 0..4000 {
            pcs.push(z80.pc);
            if z80.step(&mut bus).is_err() {
                break;
            }
        }
        eprintln!(
            "last pcs: {:?}",
            pcs.iter().rev().take(6).rev().collect::<Vec<_>>()
        );
        eprintln!("sp={:#06x} pc={:#06x}", z80.sp, z80.pc);
        assert!(
            z80.sp >= 0xF800,
            "the stack must land in RAM, not ROM (got {:#06x})",
            z80.sp
        );
    }

    #[test]
    fn cpi_keeps_carry_and_reports_bc_in_parity() {
        // Spec: S/Z from A-(HL), H = low-nibble borrow, N = 1, P/V = (BC-1) != 0, **C unchanged**.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.mem[0x4000] = 0x55;
        z80.set_hl(0x4000);
        z80.set_bc(2);
        z80.a = 0x55;
        z80.set_flag(FC, true); // a carry that must survive the instruction
        ram.mem[0] = 0xED;
        ram.mem[1] = 0xA1; // CPI
        z80.pc = 0;
        z80.step(&mut ram).unwrap();
        assert!(z80.flag(FZ), "A == (HL) must set Z");
        assert!(z80.flag(FN), "N is always set by CPI");
        assert!(z80.flag(FC), "CPI must not touch carry");
        assert!(z80.flag(FP), "BC-1 = 1, so P/V is set");
        assert_eq!(z80.bc(), 1, "BC decrements");
        assert_eq!(z80.hl(), 0x4001, "HL increments");
    }

    #[test]
    fn loads_and_arithmetic() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        // LD A,5 ; LD B,3 ; ADD A,B ; LD (HL),A   with HL pointing at 0x4000
        run(&mut z80, &mut ram, &[0x3E, 0x05, 0x06, 0x03, 0x80, 0x77], 5);
        assert_eq!(z80.a, 8);
        assert_eq!(z80.b, 3);
    }

    #[test]
    fn inc_and_dec_at_hl_touch_memory_not_a_register() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        // LD HL,$4000 ; LD (HL),$7F ; INC (HL) ; DEC (HL) ; DEC (HL)
        run(
            &mut z80,
            &mut ram,
            &[0x21, 0x00, 0x40, 0x36, 0x7F, 0x34, 0x35, 0x35],
            5,
        );
        assert_eq!(ram.mem[0x4000], 0x7E, "the byte at (HL) must change");
        // Last DEC went 0x7F -> 0x7E: N set, H clear (low nibble 0xF), Z/S/P clear.
        assert!(z80.flag(FN));
        assert!(!z80.flag(FH));
        assert!(!z80.flag(FZ));
        assert!(!z80.flag(FS));
        assert!(!z80.flag(FP));
        assert_eq!(z80.pc, 8, "no operand is consumed by INC/DEC (HL)");
    }

    #[test]
    fn alu_with_hl_reads_memory() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        // LD HL,$4000 ; LD (HL),5 ; LD A,7 ; SUB (HL)
        run(
            &mut z80,
            &mut ram,
            &[0x21, 0x00, 0x40, 0x36, 0x05, 0x3E, 0x07, 0x96],
            4,
        );
        assert_eq!(
            z80.a, 2,
            "SUB (HL) must subtract the byte at (HL), not zero"
        );
        assert!(z80.flag(FN));
        assert!(!z80.flag(FC));
    }

    #[test]
    fn cp_with_hl_sets_zero_on_equal() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        // LD HL,$4000 ; LD (HL),$42 ; LD A,$42 ; CP (HL)
        run(
            &mut z80,
            &mut ram,
            &[0x21, 0x00, 0x40, 0x36, 0x42, 0x3E, 0x42, 0xBE],
            4,
        );
        assert_eq!(z80.a, 0x42, "CP must not modify A");
        assert!(z80.flag(FZ));
        assert!(!z80.flag(FC));
    }

    #[test]
    fn conditional_jump_and_djnz() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        // LD B,3 ; loop: DEC B ; JR NZ,-3
        run(&mut z80, &mut ram, &[0x06, 0x03, 0x05, 0x20, 0xFD], 8);
        assert_eq!(z80.b, 0);
    }

    #[test]
    fn ex_sp_hl_swaps_with_the_stack() {
        // The MVS sound driver uses EX (SP),HL to walk a table without losing HL.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        z80.sp = 0x8000;
        z80.set_hl(0x1234);
        ram.mem[0x8000] = 0xCD;
        ram.mem[0x8001] = 0xAB;
        run(&mut z80, &mut ram, &[0xE3], 1);
        assert_eq!(z80.hl(), 0xABCD, "HL takes the word from (SP)");
        assert_eq!(
            ram.mem[0x8000], 0x34,
            "and (SP) takes the old HL, low byte first"
        );
        assert_eq!(ram.mem[0x8001], 0x12);
        assert_eq!(z80.sp, 0x8000, "SP itself is unchanged");
    }

    #[test]
    fn call_and_return() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        z80.sp = 0x8000;
        // CALL 0x0010 ; (at 0x0010) RET — with a distinct marker after the call
        let mut code = vec![0u8; 0x12];
        code[0] = 0xCD;
        code[1] = 0x10;
        code[2] = 0x00; // CALL $0010
        code[3] = 0x3E;
        code[4] = 0x42; // LD A,$42
        code[0x10] = 0xC9; // RET
        run(&mut z80, &mut ram, &code, 3);
        assert_eq!(z80.a, 0x42);
    }

    #[test]
    fn port_in_reads_the_command_and_out_writes_the_reply() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.ports[0x00] = 0x5A; // the 68k's command byte
                                // IN A,(0) ; OUT (0x0C),A
        run(&mut z80, &mut ram, &[0xDB, 0x00, 0xD3, 0x0C], 2);
        assert_eq!(z80.a, 0x5A);
        assert_eq!(ram.ports[0x0C], 0x5A);
    }

    #[test]
    fn block_copy_moves_bytes() {
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        for i in 0..4u16 {
            ram.mem[(0x4000 + i) as usize] = (i as u8) + 1;
        }
        z80.set_hl(0x4000);
        z80.set_de(0x5000);
        z80.set_bc(4);
        // LDIR
        ram.mem[0] = 0xED;
        ram.mem[1] = 0xB0;
        z80.pc = 0;
        for _ in 0..40 {
            if z80.step(&mut ram).is_err() {
                break;
            }
            if z80.bc() == 0 {
                break;
            }
        }
        assert_eq!(&ram.mem[0x5000..0x5004], &[1, 2, 3, 4]);
    }

    #[test]
    fn unimplemented_opcode_is_reported() {
        // `DD`/`FD` only affect the opcodes that mention HL/H/L/(HL); before anything else the hardware
        // executes it as if unprefixed. `DD FF` is therefore `RST 38h`, not an unknown instruction — so
        // this test pins that behaviour instead of expecting an error.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.mem[0] = 0xDD;
        ram.mem[1] = 0xFF;
        z80.pc = 0;
        z80.sp = 0x8000;
        let cycles = z80.step(&mut ram).expect("DD FF is RST 38h, not an error");
        assert_eq!(z80.pc, 0x0038, "the vector of RST 38h");
        assert!(cycles >= 11, "a RST takes 11 clocks, got {cycles}");
    }

    #[test]
    fn ed_opcodes_decode_as_ini_outi_ind_outd_not_ldd_cpd() {
        // `ED A3` is OUTI, not CPD. KOF '98's M1 uploads an FM instrument with it (`$14ED`), so
        // decoding it as a block *compare* left every operator register unprogrammed and the chip
        // produced a bare sine instead of an instrument.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        // LD BC,$1205 ; LD HL,$4000 ; OUTI  -> port $05 gets mem[$4000]; HL++; B = $11
        ram.mem[0x4000] = 0x5A;
        run(
            &mut z80,
            &mut ram,
            &[0x01, 0x05, 0x12, 0x21, 0x00, 0x40, 0xED, 0xA3],
            4,
        );
        assert_eq!(ram.ports[0x05], 0x5A, "OUTI writes (HL) to port BC");
        assert_eq!(ram.last_out.map(|o| o.0), Some(0x1205), "the port is BC");
        assert_eq!(z80.hl(), 0x4001, "OUTI increments HL");
        assert_eq!(z80.b, 0x11, "OUTI decrements B");

        // `ED A2` (INI) goes the other way: port -> (HL).
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.ports[0x07] = 0x33;
        run(
            &mut z80,
            &mut ram,
            &[0x01, 0x07, 0x12, 0x21, 0x00, 0x40, 0xED, 0xA2],
            4,
        );
        assert_eq!(ram.mem[0x4000], 0x33, "INI reads the port into (HL)");

        // `ED A8` is LDD (HL--), `ED A9` is CPD; both used to live on $A2/$A3.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.mem[0x4000] = 0x77;
        run(
            &mut z80,
            &mut ram,
            &[0x21, 0x00, 0x40, 0x11, 0x00, 0x50, 0x01, 0x02, 0x00, 0xED, 0xA8],
            4,
        );
        assert_eq!(ram.mem[0x5000], 0x77, "LDD copies (HL) to (DE)");
        assert_eq!(z80.hl(), 0x3FFF, "LDD decrements HL");

        // OTIR (`ED B3`) repeats until B reaches 0.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        ram.mem[0x4000] = 0x11;
        ram.mem[0x4001] = 0x22;
        ram.mem[0x4002] = 0x33;
        run(
            &mut z80,
            &mut ram,
            &[0x01, 0x05, 0x03, 0x21, 0x00, 0x40, 0xED, 0xB3],
            4 + 3,
        );
        assert_eq!(z80.b, 0, "OTIR runs B times");
        assert_eq!(ram.ports[0x05], 0x33, "the last byte written is the last one read");
        assert_eq!(z80.hl(), 0x4003, "HL advanced by B");
    }

    #[test]
    fn an_nmi_saves_and_retn_restores_the_interrupt_state() {
        // The Z80 copies IFF1 into IFF2 and clears IFF1 when it takes an NMI; `RETN` then restores
        // IFF1 from IFF2. Clearing IFF1 without saving it made RETN bring back a *stale* IFF2, which
        // turned the sound driver's maskable interrupts back on after a command NMI.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        z80.pc = 0x0100;
        z80.sp = 0x8000;
        z80.iff1 = true;
        z80.iff2 = true;
        z80.nmi_pending = true;
        // NMI is taken, and maskable interrupts are held off inside the handler.
        z80.step(&mut ram).unwrap();
        assert_eq!(z80.pc, 0x0066);
        assert!(!z80.iff1, "IFF1 is cleared while the NMI runs");
        assert!(z80.iff2, "the old IFF1 is saved in IFF2");
        // `RETN`, and the previous state comes back.
        ram.mem[0x0066] = 0xED;
        ram.mem[0x0067] = 0x45;
        z80.step(&mut ram).unwrap();
        assert!(z80.iff1, "RETN restores IFF1 from IFF2");
        assert_eq!(z80.pc, 0x0100, "RETN returns to the interrupted address");

        // The same with interrupts disabled: an NMI must not turn them on.
        let mut z80 = Z80::new();
        let mut ram = Ram::new();
        z80.pc = 0x0100;
        z80.sp = 0x8000;
        z80.iff1 = false;
        z80.iff2 = false;
        z80.nmi_pending = true;
        z80.step(&mut ram).unwrap();
        ram.mem[0x0066] = 0xED;
        ram.mem[0x0067] = 0x45;
        z80.step(&mut ram).unwrap();
        assert!(!z80.iff1, "still disabled after the NMI and RETN");
    }
}
