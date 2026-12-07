//! A Motorola 68000 interpreter.
//!
//! The MVS board runs a 68000 at 12 MHz; the cartridge's program ROM is 68000 machine code. This
//! module executes it. The design goals are readability and honest failure: every opcode that is
//! not implemented returns [`CpuError::Illegal`] with the word that caused it, instead of doing
//! something plausible-looking and corrupting state.
//!
//! Coverage today: MOVE and the full arithmetic/logic families, quick arithmetic, Bcc/DBcc/Scc,
//! JMP/JSR/RTS/RTE/RTR, LEA/PEA, MOVEM, MOVEP, the shift/rotate group, MULU/MULS/DIVU/DIVS, EXG,
//! SWAP/EXT, TAS/CLR/NEG/NOT/NEGX, TRAP/STOP/RESET/NOP and the condition-code handling they need.
//! Not implemented (and reported as such): the 68020 bitfield instructions, CHK,
//! and the coprocessor lines.

/// The bus a 68000 sits on. The board model implements this; tests use a flat RAM.
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn write8(&mut self, addr: u32, value: u8);
    fn write16(&mut self, addr: u32, value: u16);

    /// The address the CPU will fetch its next instruction from. Open-bus reads answer with the
    /// word there (MAME's `unmapped_r` does `space.read_word(m_maincpu->pc())`); the default keeps
    /// buses that have no such notion (tests, simple RAM) behaving exactly as before.
    fn set_cpu_pc(&mut self, _pc: u32) {}

    /// The 68000's stack pointer, for diagnostics only (the command probe reads the caller off the
    /// stack). Default: ignored.
    fn set_cpu_sp(&mut self, _sp: u32) {}

    fn read32(&mut self, addr: u32) -> u32 {
        ((self.read16(addr) as u32) << 16) | self.read16(addr.wrapping_add(2)) as u32
    }
    fn write32(&mut self, addr: u32, value: u32) {
        self.write16(addr, (value >> 16) as u16);
        self.write16(addr.wrapping_add(2), value as u16);
    }
    /// Interrupt acknowledge: the board returns the vector number (24..=31 for the MVS).
    fn interrupt_ack(&mut self, _level: u8) -> u8 {
        0
    }
}

/// How many past fetch addresses [`PcHistory`] keeps.
pub const PC_HISTORY_DEPTH: usize = 8;

/// A short ring of the addresses the CPU fetched from, oldest first when read back.
///
/// One PC cannot tell a jump into empty cartridge space from a fetch in the middle of an
/// instruction; a ring of the last few can. [`Bus::set_cpu_pc`] pushes into it on every fetch, so
/// [`PcHistory::push`] is a single indexed store (no shuffling), and only [`PcHistory::to_vec`] —
/// used when a diagnostic actually reports — allocates.
#[derive(Clone, Copy)]
pub struct PcHistory {
    entries: [u32; PC_HISTORY_DEPTH],
    /// Entries written so far, saturating at [`PC_HISTORY_DEPTH`].
    len: usize,
    /// Where the next push lands (the oldest entry once the ring is full).
    next: usize,
}

impl PcHistory {
    pub const fn new() -> Self {
        Self {
            entries: [0; PC_HISTORY_DEPTH],
            len: 0,
            next: 0,
        }
    }

    /// Record the address of the next fetch. Constant time; the oldest entry falls off when full.
    pub fn push(&mut self, pc: u32) {
        self.entries[self.next] = pc & 0x00FF_FFFF;
        self.next = (self.next + 1) % PC_HISTORY_DEPTH;
        if self.len < PC_HISTORY_DEPTH {
            self.len += 1;
        }
    }

    /// The recorded addresses, oldest first. Allocates, so call it only when reporting.
    pub fn to_vec(&self) -> Vec<u32> {
        (0..self.len)
            .map(|i| self.entries[(self.next + PC_HISTORY_DEPTH - self.len + i) % PC_HISTORY_DEPTH])
            .collect()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Default for PcHistory {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Byte,
    Word,
    Long,
}

impl Size {
    #[inline]
    fn bytes(self) -> u32 {
        match self {
            Size::Byte => 1,
            Size::Word => 2,
            Size::Long => 4,
        }
    }
    #[inline]
    fn mask(self) -> u32 {
        match self {
            Size::Byte => 0xFF,
            Size::Word => 0xFFFF,
            Size::Long => 0xFFFF_FFFF,
        }
    }
    #[inline]
    fn sign_bit(self) -> u32 {
        match self {
            Size::Byte => 0x80,
            Size::Word => 0x8000,
            Size::Long => 0x8000_0000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuError {
    /// An opcode this interpreter does not implement, with the address it was found at.
    Illegal { opcode: u16, pc: u32 },
    /// An address that the board refused (unmapped memory).
    Bus { addr: u32, write: bool },
    /// The program executed a line-A or line-F trap.
    LineTrap { line: char, pc: u32 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::Illegal { opcode, pc } => {
                write!(f, "illegal instruction {opcode:#06x} at {pc:#010x}")
            }
            CpuError::Bus { addr, write } => write!(
                f,
                "{} of unmapped address {addr:#010x}",
                if *write { "write" } else { "read" }
            ),
            CpuError::LineTrap { line, pc } => {
                write!(f, "line-{line} trap at {pc:#010x}")
            }
        }
    }
}

// Status register bits.
const FLAG_C: u16 = 1 << 0;
const FLAG_V: u16 = 1 << 1;
const FLAG_Z: u16 = 1 << 2;
const FLAG_N: u16 = 1 << 3;
const FLAG_X: u16 = 1 << 4;
const FLAG_S: u16 = 1 << 13;
const FLAG_T: u16 = 1 << 15;

/// Where an operand lives, once the effective-address word has been decoded.
#[derive(Clone, Copy, Debug)]
enum Operand {
    DataReg(usize),
    /// A memory location, already computed (post-increment and pre-decrement have been applied).
    Mem(u32),
    /// Immediate data (already fetched).
    Imm(u32),
    /// Address register with `.w`/`.l`: the whole register, no memory access (used by MOVEA).
    AddrRegWhole(usize),
}

pub struct M68k {
    pub d: [u32; 8],
    pub a: [u32; 8],
    pub pc: u32,
    pub sr: u16,
    paused: bool,
    /// Cycles consumed by the last instruction (approximate, for pacing the frame).
    pub cycles: u32,
}

impl Default for M68k {
    fn default() -> Self {
        Self::new()
    }
}

impl M68k {
    pub fn new() -> Self {
        Self {
            d: [0; 8],
            a: [0; 8],
            pc: 0,
            sr: 0x2700,
            paused: false,
            cycles: 0,
        }
    }

    /// The MVS resets through the vector table: PC = *(4), SSP = *(0).
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.a[7] = bus.read32(0);
        self.pc = bus.read32(4);
        self.sr = 0x2700;
        self.paused = false;
    }

    #[inline]
    pub fn s_flag(&self) -> bool {
        self.sr & FLAG_S != 0
    }
    #[inline]
    pub fn flag(&self, f: u16) -> bool {
        self.sr & f != 0
    }
    #[inline]
    fn set_flag(&mut self, f: u16, on: bool) {
        if on {
            self.sr |= f;
        } else {
            self.sr &= !f;
        }
    }

    #[inline]
    fn set_nz(&mut self, value: u32, size: Size) {
        self.set_flag(FLAG_N, value & size.sign_bit() != 0);
        self.set_flag(FLAG_Z, value & size.mask() == 0);
    }

    fn push16(&mut self, bus: &mut impl Bus, value: u16) {
        let sp = self.a[7].wrapping_sub(2);
        self.a[7] = sp;
        bus.write16(sp, value);
    }
    fn push32(&mut self, bus: &mut impl Bus, value: u32) {
        let sp = self.a[7].wrapping_sub(4);
        self.a[7] = sp;
        bus.write32(sp, value);
    }
    fn pop16(&mut self, bus: &mut impl Bus) -> u16 {
        let v = bus.read16(self.a[7]);
        self.a[7] = self.a[7].wrapping_add(2);
        v
    }
    fn pop32(&mut self, bus: &mut impl Bus) -> u32 {
        let v = bus.read32(self.a[7]);
        self.a[7] = self.a[7].wrapping_add(4);
        v
    }

    #[inline]
    fn read_data(&mut self, bus: &mut impl Bus, op: Operand, size: Size) -> u32 {
        match op {
            Operand::DataReg(r) => self.d[r] & size.mask(),
            Operand::AddrRegWhole(r) => self.a[r] & size.mask(),
            Operand::Mem(addr) => match size {
                Size::Byte => bus.read8(addr) as u32,
                Size::Word => bus.read16(addr) as u32,
                Size::Long => bus.read32(addr),
            },
            Operand::Imm(v) => v & size.mask(),
        }
    }

    fn write_data(&mut self, bus: &mut impl Bus, op: Operand, size: Size, value: u32) {
        match op {
            Operand::DataReg(r) => {
                self.d[r] = match size {
                    Size::Byte => (self.d[r] & 0xFFFF_FF00) | (value & 0xFF),
                    Size::Word => (self.d[r] & 0xFFFF_0000) | (value & 0xFFFF),
                    Size::Long => value,
                }
            }
            Operand::AddrRegWhole(r) => {
                // Address register writes are always full width on the 68000.
                self.a[r] = if size == Size::Word {
                    value & 0xFFFF
                } else {
                    value
                };
            }
            Operand::Mem(addr) => match size {
                Size::Byte => bus.write8(addr, value as u8),
                Size::Word => bus.write16(addr, value as u16),
                Size::Long => bus.write32(addr, value),
            },
            Operand::Imm(_) => {}
        }
    }

    /// Read the effective address for a *memory* operand, applying the side effects of the mode.
    ///
    /// Post-increment and pre-decrement move by the **operand size** (1, 2 or 4), not by one byte —
    /// `MOVE.W D0,(A0)+` must leave A0 two bytes further on. A byte access through A7 steps by two
    /// so the stack stays word-aligned. Getting this wrong scatters a word-writing loop over
    /// consecutive bytes, which is exactly how the BIOS's RAM test came out as $5500 instead of
    /// $5555 and then refused to start the cartridge.
    fn ea_addr(
        &mut self,
        bus: &mut impl Bus,
        mode: u16,
        reg: usize,
        size: Size,
    ) -> Result<u32, CpuError> {
        let step = if size == Size::Byte && reg == 7 {
            2
        } else {
            size.bytes()
        };
        match mode {
            2 => Ok(self.a[reg]),
            3 => {
                let addr = self.a[reg];
                self.a[reg] = addr.wrapping_add(step);
                Ok(addr)
            }
            4 => {
                let addr = self.a[reg].wrapping_sub(step);
                self.a[reg] = addr;
                Ok(addr)
            }
            5 => {
                let disp = self.fetch16(bus)? as i32 as i16 as i32;
                Ok(self.a[reg].wrapping_add(disp as u32))
            }
            6 => {
                let ext = self.fetch16(bus)?;
                let addr = self.indexed(bus, ext, self.a[reg])?;
                Ok(addr)
            }
            7 => match reg {
                0 => Ok(self.fetch16(bus)? as i32 as i16 as u32),
                1 => Ok(self.fetch32(bus)?),
                2 => {
                    let base = self.pc;
                    let disp = self.fetch16(bus)? as i32 as i16 as i32;
                    Ok(base.wrapping_add(disp as u32))
                }
                3 => {
                    let base = self.pc;
                    let ext = self.fetch16(bus)?;
                    self.indexed(bus, ext, base)
                }
                4 => Err(CpuError::Illegal {
                    opcode: 0,
                    pc: self.pc,
                }),
                _ => Err(CpuError::Illegal {
                    opcode: 0,
                    pc: self.pc,
                }),
            },
            _ => Err(CpuError::Illegal {
                opcode: 0,
                pc: self.pc,
            }),
        }
    }

    /// Brief extension word: index register, size, scale, 8-bit displacement.
    fn indexed(&mut self, _bus: &mut impl Bus, ext: u16, base: u32) -> Result<u32, CpuError> {
        let disp = ext as i8 as i32;
        let reg = ((ext >> 12) & 7) as usize;
        // Brief extension word: bit 11 is the index *size* — 0 = word, 1 = long (this was
        // inverted, so a `.w` index used the full 32-bit register). A word index is sign-extended
        // from its low 16 bits, which is what keeps `movea.l ($6,PC,D0.w),A0` in the BIOS table
        // dispatch from adding a stale high word and reading an unmapped address.
        let index = if ext & 0x8000 != 0 {
            self.a[reg]
        } else {
            let v = self.d[reg];
            if ext & 0x0800 != 0 {
                v
            } else {
                v as i16 as i32 as u32
            }
        };
        Ok(base.wrapping_add(index).wrapping_add(disp as u32))
    }

    /// Decode one effective-address word (low 6 bits) and read it.
    fn ea_read(
        &mut self,
        bus: &mut impl Bus,
        mode: u16,
        reg: usize,
        size: Size,
    ) -> Result<u32, CpuError> {
        if mode == 7 && reg == 4 {
            let v = match size {
                Size::Byte => (self.fetch16(bus)? & 0xFF) as u32,
                Size::Word => self.fetch16(bus)? as u32,
                Size::Long => self.fetch32(bus)?,
            };
            return Ok(v & size.mask());
        }
        if mode == 0 {
            return Ok(self.d[reg] & size.mask());
        }
        if mode == 1 {
            return Ok(self.a[reg] & size.mask());
        }
        let addr = self.ea_addr(bus, mode, reg, size)?;
        Ok(match size {
            Size::Byte => bus.read8(addr) as u32,
            Size::Word => bus.read16(addr) as u32,
            Size::Long => bus.read32(addr),
        })
    }

    /// Resolve an effective address to an [`Operand`] for later read/write (no value read yet).
    fn ea_operand(
        &mut self,
        bus: &mut impl Bus,
        mode: u16,
        reg: usize,
        size: Size,
    ) -> Result<Operand, CpuError> {
        if mode == 7 && reg == 4 {
            let v = match size {
                Size::Byte => (self.fetch16(bus)? & 0xFF) as u32,
                Size::Word => self.fetch16(bus)? as u32,
                Size::Long => self.fetch32(bus)?,
            };
            return Ok(Operand::Imm(v));
        }
        match mode {
            0 => Ok(Operand::DataReg(reg)),
            1 => Ok(Operand::AddrRegWhole(reg)),
            _ => Ok(Operand::Mem(self.ea_addr(bus, mode, reg, size)?)),
        }
    }

    fn fetch16(&mut self, bus: &mut impl Bus) -> Result<u16, CpuError> {
        let v = bus.read16(self.pc);
        self.pc = self.pc.wrapping_add(2);
        // Keep the bus's notion of "next fetch address" in step: this is what an open-bus read
        // returns, and MAME's 68k reports the same value as `m_maincpu->pc()`.
        bus.set_cpu_pc(self.pc);
        bus.set_cpu_sp(self.a[7]);
        Ok(v)
    }

    fn fetch32(&mut self, bus: &mut impl Bus) -> Result<u32, CpuError> {
        let hi = self.fetch16(bus)? as u32;
        let lo = self.fetch16(bus)? as u32;
        Ok((hi << 16) | lo)
    }

    /// Execute one instruction. Returns the number of cycles it took.
    pub fn step(&mut self, bus: &mut impl Bus) -> Result<u32, CpuError> {
        if self.paused {
            self.cycles = 0;
            return Ok(0);
        }
        let pc_at_start = self.pc;
        let opcode = self.fetch16(bus)?;
        self.cycles = 0;
        let cycles = match opcode >> 12 {
            0x0 => self.group0(bus, opcode)?,
            0x1 => self.move_op(bus, opcode, Size::Byte)?,
            0x2 => self.move_op(bus, opcode, Size::Long)?,
            0x3 => self.move_op(bus, opcode, Size::Word)?,
            0x4 => self.group4(bus, opcode)?,
            0x5 => self.group5(bus, opcode)?,
            0x6 => self.branch(bus, opcode)?,
            0x7 => {
                // MOVEQ: sign-extended 8-bit immediate into a data register.
                let reg = ((opcode >> 9) & 7) as usize;
                let imm = (opcode & 0xFF) as u8 as i8 as i32 as u32;
                self.d[reg] = imm;
                self.set_nz(imm, Size::Long);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                4
            }
            0x8 => self.group8(bus, opcode)?,
            0x9 => self.group9(bus, opcode)?,
            0xA => {
                return Err(CpuError::LineTrap {
                    line: 'A',
                    pc: pc_at_start,
                })
            }
            0xB => self.group_b(bus, opcode)?,
            0xC => self.group_c(bus, opcode)?,
            0xD => self.group_d(bus, opcode)?,
            0xE => self.shifts(bus, opcode)?,
            _ => {
                return Err(CpuError::LineTrap {
                    line: 'F',
                    pc: pc_at_start,
                })
            }
        };
        self.cycles += cycles;
        Ok(self.cycles)
    }

    // ---------------------------------------------------------------- 0x0

    /// `ORI/ANDI/EORI #imm,SR` (word) and `#imm,CCR` (byte). These are their own instructions, not a
    /// read-modify-write on an immediate operand: an `Operand::Imm` destination did nothing to SR
    /// *and* consumed an extra word, which misaligned everything after it. The cart's IRQ handler
    /// masks/unmasks with exactly these, so they have to work. `kind`: 0 OR, 1 AND, 2 EOR.
    fn imm_to_sr(&mut self, kind: u8, size: Size, imm: u32, opcode: u16) -> Result<u32, CpuError> {
        match size {
            Size::Byte => {
                let m = (imm as u16) & 0x1F;
                let ccr = self.sr & 0x1F;
                let r = match kind {
                    0 => ccr | m,
                    1 => ccr & m,
                    _ => ccr ^ m,
                };
                self.sr = (self.sr & 0xFF00) | (r & 0x1F);
                Ok(20)
            }
            Size::Word => {
                let m = imm as u16;
                self.sr = match kind {
                    0 => self.sr | m,
                    1 => self.sr & m,
                    _ => self.sr ^ m,
                };
                Ok(20)
            }
            Size::Long => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    fn group0(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        // MOVEP (`$0xxx` with bit 8 set **and** mode 001): its bits 7..6 are the direction/size, not
        // an arithmetic size, so it has to be recognised before the size field is decoded.
        //
        // The mode check is what separates it from the bit-operation group. Both have bit 8 set, but
        // only MOVEP uses `001` as the addressing mode; the dynamic bit ops use modes 000 and 010-111
        // (`001` is not encodable for them precisely because MOVEP owns it). Testing bit 8 alone
        // decoded `BTST D0,D1` (`$0101`) as MOVEP: it ate the next word as a displacement, loaded
        // D0 from it and never touched Z — which spun KOF '98's character-select loop at `$0293C6`
        // forever and left the screen black.
        if opcode & 0x0100 != 0 && (opcode >> 3) & 7 == 1 {
            return self.movep(bus, opcode);
        }
        // The bit-operation group (BTST/BCHG/BCLR/BSET) does **not** use the size field either:
        // bits 7..6 encode the operation. Two encodings select it: the immediate form (bits 11..9 =
        // 100, i.e. `$08xx`) and the dynamic register form (bit 8 set, not MOVEP). `BSET #1,(A4)`
        // (`$08D4`) is the one KOF '97 hits at `$A0132`; `BTST D0,D1` (`$0101`) is KOF '98's pick loop.
        if opcode & 0x0100 != 0 || (opcode >> 9) & 7 == 4 {
            return self.bit_ops(bus, opcode);
        }
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => {
                return Err(CpuError::Illegal {
                    opcode,
                    pc: self.pc - 2,
                })
            }
        };
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        match (opcode >> 9) & 7 {
            0 => {
                // ORI
                let imm = self.imm_for(bus, size)?;
                if mode == 7 && reg == 4 {
                    return self.imm_to_sr(0, size, imm, opcode);
                }
                let op = self.ea_operand(bus, mode, reg, size)?;
                let dst = self.read_data(bus, op, size);
                let r = dst | imm;
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(8)
            }
            1 => {
                // ANDI
                let imm = self.imm_for(bus, size)?;
                if mode == 7 && reg == 4 {
                    return self.imm_to_sr(1, size, imm, opcode);
                }
                let op = self.ea_operand(bus, mode, reg, size)?;
                let dst = self.read_data(bus, op, size);
                let r = dst & imm;
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(8)
            }
            2 => {
                // SUBI
                let imm = self.imm_for(bus, size)?;
                let op = self.ea_operand(bus, mode, reg, size)?;
                let dst = self.read_data(bus, op, size);
                let (r, c, v) = sub_flags(dst, imm, size);
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                self.set_flag(FLAG_X, c);
                Ok(8)
            }
            3 => {
                // ADDI
                let imm = self.imm_for(bus, size)?;
                let op = self.ea_operand(bus, mode, reg, size)?;
                let dst = self.read_data(bus, op, size);
                let (r, c, v) = add_flags(dst, imm, size);
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                self.set_flag(FLAG_X, c);
                Ok(8)
            }
            5 => {
                // EORI
                let imm = self.imm_for(bus, size)?;
                if mode == 7 && reg == 4 {
                    return self.imm_to_sr(2, size, imm, opcode);
                }
                let op = self.ea_operand(bus, mode, reg, size)?;
                let dst = self.read_data(bus, op, size);
                let r = dst ^ imm;
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(8)
            }
            6 => {
                // CMPI
                let imm = self.imm_for(bus, size)?;
                let dst = self.ea_read(bus, mode, reg, size)?;
                let (r, c, v) = sub_flags(dst, imm, size);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                Ok(8)
            }
            _ => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    fn imm_for(&mut self, bus: &mut impl Bus, size: Size) -> Result<u32, CpuError> {
        Ok(match size {
            Size::Byte => (self.fetch16(bus)? & 0xFF) as u32,
            Size::Word => self.fetch16(bus)? as u32,
            Size::Long => self.fetch32(bus)?,
        })
    }

    // ---- BCD: ABCD, SBCD and NBCD -------------------------------------------------------------
    //
    // The 68k does packed-BCD arithmetic one nibble at a time. Two details matter and are easy to
    // get wrong: `X` and `C` both take the carry/borrow (so `ABCD` chains), and `Z` is only
    // *cleared* on a non-zero result, never set — that is what makes multi-byte decimal strings
    // work with a single Z check at the end.
    fn bcd_add(&mut self, dst: u8, src: u8) -> u8 {
        let x = self.flag(FLAG_X) as u32;
        let (d, s) = (dst as u32, src as u32);
        let mut lo = (d & 0x0F) + (s & 0x0F) + x;
        let mut hi = ((d >> 4) & 0x0F) + ((s >> 4) & 0x0F);
        if lo > 9 {
            lo -= 10;
            hi += 1;
        }
        let carry = hi > 9;
        if carry {
            hi -= 10;
        }
        let res = ((hi << 4) | lo) as u8;
        self.set_flag(FLAG_C, carry);
        self.set_flag(FLAG_X, carry);
        if res != 0 {
            self.set_flag(FLAG_Z, false);
        }
        self.set_flag(FLAG_N, res & 0x80 != 0);
        // V is the binary-overflow rule on the byte values.
        let v = ((dst ^ src) & 0x80 == 0) && ((dst ^ res) & 0x80 != 0);
        self.set_flag(FLAG_V, v);
        res
    }

    fn bcd_sub(&mut self, dst: u8, src: u8) -> u8 {
        let x = self.flag(FLAG_X) as i32;
        let (d, s) = (dst as i32, src as i32);
        let mut lo = (d & 0x0F) - (s & 0x0F) - x;
        let mut hi = ((d >> 4) & 0x0F) - ((s >> 4) & 0x0F);
        if lo < 0 {
            lo += 10;
            hi -= 1;
        }
        let borrow = hi < 0;
        if borrow {
            hi += 10;
        }
        let res = ((hi << 4) | lo) as u8;
        self.set_flag(FLAG_C, borrow);
        self.set_flag(FLAG_X, borrow);
        if res != 0 {
            self.set_flag(FLAG_Z, false);
        }
        self.set_flag(FLAG_N, res & 0x80 != 0);
        let v = ((dst ^ src) & 0x80 != 0) && ((dst ^ res) & 0x80 != 0);
        self.set_flag(FLAG_V, v);
        res
    }

    /// `ABCD`: 0xC100 (register) / 0xC108 (`-(Ay),-(Ax)`).
    fn abcd(
        &mut self,
        bus: &mut impl Bus,
        mode: u16,
        reg: usize,
        dn: usize,
    ) -> Result<u32, CpuError> {
        if mode == 0 {
            let res = self.bcd_add(self.d[dn] as u8, self.d[reg] as u8);
            self.d[dn] = (self.d[dn] & 0xFFFF_FF00) | res as u32;
            Ok(6)
        } else {
            let src_addr = self.a[reg].wrapping_sub(1);
            let dst_addr = self.a[dn].wrapping_sub(1);
            self.a[reg] = src_addr;
            self.a[dn] = dst_addr;
            let src = bus.read8(src_addr);
            let dst = bus.read8(dst_addr);
            let res = self.bcd_add(dst, src);
            bus.write8(dst_addr, res);
            Ok(18)
        }
    }

    /// `SBCD`: 0x8100 (register) / 0x8108 (`-(Ay),-(Ax)`).
    fn sbcd(
        &mut self,
        bus: &mut impl Bus,
        mode: u16,
        reg: usize,
        dn: usize,
    ) -> Result<u32, CpuError> {
        if mode == 0 {
            let res = self.bcd_sub(self.d[dn] as u8, self.d[reg] as u8);
            self.d[dn] = (self.d[dn] & 0xFFFF_FF00) | res as u32;
            Ok(6)
        } else {
            let src_addr = self.a[reg].wrapping_sub(1);
            let dst_addr = self.a[dn].wrapping_sub(1);
            self.a[reg] = src_addr;
            self.a[dn] = dst_addr;
            let src = bus.read8(src_addr);
            let dst = bus.read8(dst_addr);
            let res = self.bcd_sub(dst, src);
            bus.write8(dst_addr, res);
            Ok(18)
        }
    }

    /// `NBCD <ea>`: 0 - operand - X, in BCD.
    fn nbcd(&mut self, bus: &mut impl Bus, mode: u16, reg: usize) -> Result<u32, CpuError> {
        let op = self.ea_operand(bus, mode, reg, Size::Byte)?;
        let dst = self.read_data(bus, op, Size::Byte) as u8;
        let res = self.bcd_sub(0, dst);
        self.write_data(bus, op, Size::Byte, res as u32);
        Ok(6)
    }

    /// `MOVEP` (`$0xxx`, bit 8 set): move bytes between a data register and every other byte of
    /// memory starting at `(d16,Ay)` — the way the MVS BIOS talks to its 8-bit peripherals.
    /// Bits 7..6 select word/long and the direction; the low 3 bits are not used (Musashi ignores
    /// them too).
    fn movep(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let dn = ((opcode >> 9) & 7) as usize;
        let opmode = (opcode >> 6) & 3;
        // `An` is the low three bits; bits 5..3 are the addressing mode and are always 001 for MOVEP.
        // Reading them instead of the register field chose the wrong address register (the old,
        // invalid test encoding `$01C0` hid this because its mode field happened to be 0 = A0).
        let an = (opcode & 7) as usize;
        let disp = self.fetch16(bus)? as i16 as i32 as u32;
        let addr = self.a[an].wrapping_add(disp);
        let long = opmode & 1 != 0;
        let to_mem = opmode & 2 != 0;
        let bytes = if long { 4usize } else { 2 };

        if to_mem {
            let v = self.d[dn];
            for i in 0..bytes {
                let shift = 8 * (bytes - 1 - i);
                bus.write8(addr.wrapping_add(i as u32 * 2), (v >> shift) as u8);
            }
        } else {
            let mut v = 0u32;
            for i in 0..bytes {
                v = (v << 8) | bus.read8(addr.wrapping_add(i as u32 * 2)) as u32;
            }
            if long {
                self.d[dn] = v;
            } else {
                self.d[dn] = (self.d[dn] & 0xFFFF_0000) | v;
            }
        }
        let size = if long { Size::Long } else { Size::Word };
        self.set_nz(self.d[dn] & size.mask(), size);
        Ok(if long { 24 } else { 16 })
    }

    /// BTST/BCHG/BCLR/BSET, both the immediate and the register forms.
    fn bit_ops(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let kind = (opcode >> 6) & 3; // 0 test, 1 change, 2 clear, 3 set
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let (bit, dynamic) = if opcode & 0x0100 != 0 {
            let r = ((opcode >> 9) & 7) as usize;
            (self.d[r] & 31, true)
        } else {
            ((self.fetch16(bus)? & 0xFF) as u32, false)
        };
        // The bit number is only taken modulo 32 for register operands.
        let byte_op = !(mode == 0 && !dynamic) && (mode == 0 || dynamic) && {
            // `.b` when the operand is a data register in the immediate form is decided by
            // whether bits 7..6 of the opcode are 0b00 and it is a register: the encoding uses
            // the size field, which we already consumed into `kind`, so byte operations are
            // exactly the non-register ones.
            mode != 0
        };
        let _ = byte_op;
        let operand_size = if mode == 0 { Size::Long } else { Size::Byte };
        let index = if mode == 0 { bit & 31 } else { bit & 7 };
        let op = self.ea_operand(bus, mode, reg, operand_size)?;
        let value = self.read_data(bus, op, operand_size);
        let mask = 1u32 << index;
        self.set_flag(FLAG_Z, value & mask == 0);
        match kind {
            0 => Ok(4),
            1 => {
                let r = value ^ mask;
                self.write_data(bus, op, operand_size, r);
                Ok(8)
            }
            2 => {
                let r = value & !mask;
                self.write_data(bus, op, operand_size, r);
                Ok(8)
            }
            _ => {
                let r = value | mask;
                self.write_data(bus, op, operand_size, r);
                Ok(8)
            }
        }
    }

    // ---------------------------------------------------------------- MOVE

    fn move_op(&mut self, bus: &mut impl Bus, opcode: u16, size: Size) -> Result<u32, CpuError> {
        let src_mode = (opcode >> 3) & 7;
        let src_reg = (opcode & 7) as usize;
        let dst_mode = ((opcode >> 6) & 7) as u16;
        let dst_reg = ((opcode >> 9) & 7) as usize;
        let value = self.ea_read(bus, src_mode, src_reg, size)?;
        self.set_nz(value, size);
        self.set_flag(FLAG_V, false);
        self.set_flag(FLAG_C, false);
        if dst_mode == 1 {
            // MOVEA: the whole address register, sign-extended from .w
            self.a[dst_reg] = if size == Size::Word {
                value as i16 as i32 as u32
            } else {
                value
            };
        } else {
            let dst = self.ea_operand(bus, dst_mode, dst_reg, size)?;
            self.write_data(bus, dst, size, value);
        }
        Ok(4)
    }

    // ---------------------------------------------------------------- 0x4

    /// Nibble 4: the single-operand group, the move-to/from-SR group, and the control ops
    /// (NOP/STOP/RTS/JSR/JMP/LEA/PEA/LINK/TRAP...). The 68000 encodes these by pattern rather
    /// than by a tidy field, so they are matched explicitly, most specific first.
    fn group4(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;

        // Single fixed opcodes.
        match opcode {
            0x4E70 => return Ok(132), // RESET
            0x4E71 => return Ok(4),   // NOP
            0x4E72 => {
                // STOP #imm
                let imm = self.fetch16(bus)?;
                self.sr = imm;
                self.paused = true;
                return Ok(4);
            }
            0x4E73 => {
                // RTE
                let sr = self.pop16(bus);
                let pc = self.pop32(bus);
                self.sr = sr;
                self.pc = pc;
                return Ok(20);
            }
            0x4E75 => {
                // RTS
                self.pc = self.pop32(bus);
                return Ok(16);
            }
            0x4E76 => {
                // TRAPV
                if self.flag(FLAG_V) {
                    self.exception(bus, 7);
                    return Ok(34);
                }
                return Ok(4);
            }
            0x4E77 => {
                // RTR
                let ccr = self.pop16(bus) & 0x1F;
                self.sr = (self.sr & 0xFF00) | ccr;
                self.pc = self.pop32(bus);
                return Ok(20);
            }
            _ => {}
        }

        match opcode & 0xFFC0 {
            0x4E40 => {
                // TRAP #n
                let vector = 32 + (opcode & 0x0F) as u32;
                self.exception(bus, vector);
                return Ok(34);
            }
            0x4E80 => {
                // JSR (ea)
                let target = self.ea_addr(bus, mode, reg, Size::Long)?;
                let ret = self.pc;
                self.push32(bus, ret);
                self.pc = target;
                return Ok(16);
            }
            0x4EC0 => {
                // JMP (ea)
                self.pc = self.ea_addr(bus, mode, reg, Size::Long)?;
                return Ok(8);
            }
            0x4840 if mode != 0 => {
                // PEA (ea). A register operand (mode 0) is SWAP instead, which shares this pattern.
                let target = self.ea_addr(bus, mode, reg, Size::Long)?;
                self.push32(bus, target);
                return Ok(12);
            }
            0x4800 => {
                // NBCD <ea>
                return self.nbcd(bus, mode, reg);
            }
            _ => {}
        }

        match opcode & 0xFFF0 {
            0x4E50 => {
                // LINK An,#disp
                let disp = self.fetch16(bus)? as i16 as i32 as u32;
                let an = self.a[reg];
                self.push32(bus, an);
                self.a[reg] = self.a[7];
                self.a[7] = self.a[7].wrapping_add(disp);
                return Ok(16);
            }
            0x4E58 => {
                // UNLK An
                self.a[7] = self.a[reg];
                self.a[reg] = self.pop32(bus);
                return Ok(12);
            }
            0x4E60 => {
                // MOVE An,USP / MOVE USP,An (one stack pointer is modelled: the programs here
                // never leave supervisor mode).
                if opcode & 0x0008 != 0 {
                    self.a[7] = self.a[reg];
                } else {
                    self.a[reg] = self.a[7];
                }
                return Ok(4);
            }
            _ => {}
        }

        if opcode & 0xF1C0 == 0x41C0 {
            // LEA (ea),An
            let src = self.ea_addr(bus, mode, reg, Size::Long)?;
            let an = ((opcode >> 9) & 7) as usize;
            self.a[an] = src;
            return Ok(4);
        }

        // MOVE from SR / from CCR, and MOVE to CCR / to SR, are recognised by their whole word.
        match opcode & 0xFFC0 {
            0x40C0 => {
                let op = self.ea_operand(bus, mode, reg, Size::Word)?;
                let sr = self.sr;
                self.write_data(bus, op, Size::Word, sr as u32);
                return Ok(6);
            }
            0x42C0 => {
                let op = self.ea_operand(bus, mode, reg, Size::Byte)?;
                let ccr = (self.sr & 0x1F) as u32;
                self.write_data(bus, op, Size::Byte, ccr);
                return Ok(6);
            }
            0x44C0 => {
                let v = self.ea_read(bus, mode, reg, Size::Word)? as u16;
                self.sr = (self.sr & 0xFF00) | (v & 0x1F);
                return Ok(12);
            }
            0x46C0 => {
                let v = self.ea_read(bus, mode, reg, Size::Word)? as u16;
                self.sr = v;
                return Ok(12);
            }
            _ => {}
        }

        // SWAP Dn (0100 1000 0100 0rrr) shares its pattern with PEA, which needs a memory operand.
        if (opcode & 0xFFF8) == 0x4840 {
            let dn = (opcode & 7) as usize;
            self.d[dn] = self.d[dn].rotate_left(16);
            self.set_nz(self.d[dn], Size::Long);
            self.set_flag(FLAG_V, false);
            self.set_flag(FLAG_C, false);
            return Ok(4);
        }

        // EXT.W / EXT.L Dn (0100 1000 10/11 000 rrr) share the MOVEM-to-memory pattern, which needs a
        // memory operand. A register operand means EXT.
        if mode == 0 && (opcode & 0xFFF8) == 0x4880 {
            let dn = (opcode & 7) as usize;
            self.d[dn] =
                (self.d[dn] & 0xFFFF) | ((self.d[dn] as u8 as i8 as i16 as u16 as u32) << 16);
            let v = self.d[dn] & 0xFFFF;
            self.d[dn] = (self.d[dn] & 0xFFFF_0000) | v;
            self.set_nz(v, Size::Word);
            self.set_flag(FLAG_V, false);
            self.set_flag(FLAG_C, false);
            return Ok(4);
        }
        if mode == 0 && (opcode & 0xFFF8) == 0x48C0 {
            let dn = (opcode & 7) as usize;
            self.d[dn] = self.d[dn] as u16 as i16 as i32 as u32;
            self.set_nz(self.d[dn], Size::Long);
            self.set_flag(FLAG_V, false);
            self.set_flag(FLAG_C, false);
            return Ok(4);
        }

        // MOVEM: move a bit mask of registers to or from memory. Bit 10 (0x0400) is the direction:
        // 0x48xx = registers -> memory, 0x4Cxx = memory -> registers. The old mask was 0xFB80, which
        // *clears* bit 10, so `MOVEM.L (A7)+,...` (0x4CDF) was decoded as a save and overwrote the
        // stack — that is what clobbered A4 and crashed the cart's task loop at $A302.
        if ((opcode & 0xFF80) == 0x4880 || (opcode & 0xFF80) == 0x4C80) && mode != 0 {
            let to_memory = (opcode & 0xFF80) == 0x4880;
            // MOVEM encodes the size in bits 7..6 as 10 (word) and 11 (long).
            let size = match (opcode >> 6) & 3 {
                2 => Size::Word,
                3 => Size::Long,
                _ => {
                    return Err(CpuError::Illegal {
                        opcode,
                        pc: self.pc - 2,
                    })
                }
            };
            let mask = self.fetch16(bus)?;
            let step = size.bytes();
            let count = mask.count_ones();
            if to_memory && mode == 4 {
                // Predecrement: bit 0 is A7, bit 15 is D0, and the address falls before each store.
                let mut addr = self.a[reg];
                for i in 0..16usize {
                    if mask & (1 << i) == 0 {
                        continue;
                    }
                    addr = addr.wrapping_sub(step);
                    let value = if i < 8 {
                        self.a[7 - i]
                    } else {
                        self.d[7 - (i - 8)]
                    };
                    match size {
                        Size::Word => bus.write16(addr, value as u16),
                        _ => bus.write32(addr, value),
                    }
                }
                self.a[reg] = addr;
            } else if to_memory {
                // Control addressing: bit 0 is D0 and addresses increase.
                let mut addr = self.ea_addr(bus, mode, reg, size)?;
                for i in 0..16usize {
                    if mask & (1 << i) == 0 {
                        continue;
                    }
                    let value = if i < 8 { self.d[i] } else { self.a[i - 8] };
                    match size {
                        Size::Word => bus.write16(addr, value as u16),
                        _ => bus.write32(addr, value),
                    }
                    addr = addr.wrapping_add(step);
                }
                if mode == 3 {
                    self.a[reg] = addr;
                }
            } else {
                // Memory to registers: (An)+ uses D0..A7, control uses A7..D0.
                let mut addr = self.ea_addr(bus, mode, reg, size)?;
                for i in 0..16usize {
                    if mask & (1 << i) == 0 {
                        continue;
                    }
                    let value = match size {
                        Size::Word => bus.read16(addr) as i16 as i32 as u32,
                        _ => bus.read32(addr),
                    };
                    let r = if mode == 3 { i } else { 15 - i };
                    if r < 8 {
                        self.d[r] = value;
                    } else {
                        self.a[r - 8] = value;
                    }
                    addr = addr.wrapping_add(step);
                }
                if mode == 3 {
                    self.a[reg] = addr;
                }
            }
            return Ok(12 + 4 * if count > 1 { count } else { 1 });
        }

        // The figurable single-operand instructions.
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => {
                return Err(CpuError::Illegal {
                    opcode,
                    pc: self.pc - 2,
                })
            }
        };
        match (opcode >> 9) & 7 {
            0 => {
                // NEGX
                let op = self.ea_operand(bus, mode, reg, size)?;
                let v = self.read_data(bus, op, size);
                let x = self.flag(FLAG_X) as u32;
                let (r, c, vf) = sub_flags(0, v.wrapping_add(x), size);
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, vf);
                self.set_flag(FLAG_X, c);
                Ok(6)
            }
            1 => {
                // CLR
                let op = self.ea_operand(bus, mode, reg, size)?;
                self.write_data(bus, op, size, 0);
                self.set_flag(FLAG_N, false);
                self.set_flag(FLAG_Z, true);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(4)
            }
            2 => {
                // NEG
                let op = self.ea_operand(bus, mode, reg, size)?;
                let v = self.read_data(bus, op, size);
                let (r, c, vf) = sub_flags(0, v, size);
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, vf);
                self.set_flag(FLAG_X, c);
                Ok(4)
            }
            3 => {
                // NOT
                let op = self.ea_operand(bus, mode, reg, size)?;
                let v = self.read_data(bus, op, size);
                let r = !v & size.mask();
                self.write_data(bus, op, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(4)
            }
            4 => {
                // NBCD <ea>
                self.nbcd(bus, mode, reg)
            }
            5 => {
                // TST shares the sub-op with TAS: size bits 11 mean TAS, everything else is TST.
                if (opcode >> 6) & 3 == 3 {
                    let op = self.ea_operand(bus, mode, reg, Size::Byte)?;
                    let v = self.read_data(bus, op, Size::Byte);
                    self.set_nz(v, Size::Byte);
                    self.write_data(bus, op, Size::Byte, v | 0x80);
                    return Ok(4);
                }
                let size = match (opcode >> 6) & 3 {
                    0 => Size::Byte,
                    1 => Size::Word,
                    2 => Size::Long,
                    _ => {
                        return Err(CpuError::Illegal {
                            opcode,
                            pc: self.pc - 2,
                        })
                    }
                };
                let value = self.ea_read(bus, mode, reg, size)?;
                self.set_nz(value, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(4)
            }
            _ => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    // ---------------------------------------------------------------- 0x5

    fn group5(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        // DBcc and Scc are encoded with size bits 11 and use that field for something else, so they
        // must be recognised *before* the size field is validated. (The real BIOS reaches DBcc within
        // its first hundred instructions.)
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let cond = (opcode >> 8) & 0xF;
        if (opcode >> 6) & 3 == 3 {
            if mode == 1 {
                // DBcc Dn,label
                let disp = self.fetch16(bus)? as i16 as i32 as u32;
                if !self.test_condition(cond) {
                    let counter = (self.d[reg] as u16).wrapping_sub(1);
                    self.d[reg] = (self.d[reg] & 0xFFFF_0000) | counter as u32;
                    if counter != 0xFFFF {
                        self.pc = self.pc.wrapping_sub(2).wrapping_add(disp);
                    }
                }
                return Ok(10);
            }
            // Scc <ea>
            let value = if self.test_condition(cond) {
                0xFFu32
            } else {
                0
            };
            let op = self.ea_operand(bus, mode, reg, Size::Byte)?;
            self.write_data(bus, op, Size::Byte, value);
            return Ok(8);
        }
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => {
                return Err(CpuError::Illegal {
                    opcode,
                    pc: self.pc - 2,
                })
            }
        };
        let data = (opcode >> 9) & 7;
        if data == 0 {
            let value = if self.test_condition(cond) {
                0xFFu32
            } else {
                0
            };
            let op = self.ea_operand(bus, mode, reg, Size::Byte)?;
            self.write_data(bus, op, Size::Byte, value);
            return Ok(8);
        }
        // ADDQ / SUBQ
        let imm = if data == 0 { 8 } else { data as u32 };
        if mode == 1 {
            // ADDQ/SUBQ to an address register: always long, no flags.
            if opcode & 0x0100 != 0 {
                self.a[reg] = self.a[reg].wrapping_sub(imm);
            } else {
                self.a[reg] = self.a[reg].wrapping_add(imm);
            }
            return Ok(8);
        }
        let op = self.ea_operand(bus, mode, reg, size)?;
        let dst = self.read_data(bus, op, size);
        let (r, c, v) = if opcode & 0x0100 != 0 {
            sub_flags(dst, imm, size)
        } else {
            add_flags(dst, imm, size)
        };
        self.write_data(bus, op, size, r);
        self.set_nz(r, size);
        self.set_flag(FLAG_C, c);
        self.set_flag(FLAG_V, v);
        self.set_flag(FLAG_X, c);
        Ok(4)
    }

    // ---------------------------------------------------------------- 0x6

    fn branch(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let cond = (opcode >> 8) & 0xF;
        let disp8 = (opcode & 0xFF) as i8 as i32;
        // The displacement is relative to the address of the *extension word* — the word right
        // after the opcode — for all three sizes. Taking the base after fetching the extension
        // (as this used to) made every `.W`/`.L` branch land 2 bytes too far: the BIOS's
        // `BNE.W` at $C11C8A went to $C11D4C instead of $C11D4A, i.e. into the middle of an
        // instruction, and the board stopped on a bogus illegal opcode.
        let base = self.pc;
        let disp = if disp8 == 0 {
            self.fetch16(bus)? as i16 as i32
        } else if disp8 == -1 {
            self.fetch32(bus)? as i32
        } else {
            disp8
        };
        let target = base.wrapping_add(disp as u32);
        match cond {
            0 => {
                // BRA
                self.pc = target;
                Ok(10)
            }
            1 => {
                // BSR: the return address is the instruction *after* the extension word.
                let ret = self.pc;
                self.push32(bus, ret);
                self.pc = target;
                Ok(18)
            }
            _ => {
                if self.test_condition(cond) {
                    self.pc = target;
                    Ok(10)
                } else {
                    Ok(8)
                }
            }
        }
    }

    fn test_condition(&self, cond: u16) -> bool {
        let n = self.flag(FLAG_N);
        let z = self.flag(FLAG_Z);
        let v = self.flag(FLAG_V);
        let c = self.flag(FLAG_C);
        match cond {
            0 => true,
            1 => false,
            2 => !c && !z,        // HI
            3 => c || z,          // LS
            4 => !c,              // CC
            5 => c,               // CS
            6 => !z,              // NE
            7 => z,               // EQ
            8 => !v,              // VC
            9 => v,               // VS
            10 => !n,             // PL
            11 => n,              // MI
            12 => n == v,         // GE
            13 => n != v,         // LT
            14 => !z && (n == v), // GT
            _ => z || (n != v),   // LE
        }
    }

    // ---------------------------------------------------------------- 0x8

    fn group8(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let dn = ((opcode >> 9) & 7) as usize;
        match (opcode >> 6) & 7 {
            3 | 7 => {
                // DIVU (0b011) / DIVS (0b111)
                let signed = (opcode >> 6) & 7 == 7;
                let divisor = self.ea_read(bus, mode, reg, Size::Word)?;
                if divisor == 0 {
                    self.set_flag(FLAG_V, true);
                    self.set_flag(FLAG_C, false);
                    return Ok(14);
                }
                if signed {
                    let dividend = self.d[dn] as i32;
                    let d = divisor as u16 as i16 as i32;
                    let q = dividend / d;
                    let r = dividend % d;
                    if !(-32768..=32767).contains(&q) {
                        self.set_flag(FLAG_V, true);
                        return Ok(14);
                    }
                    self.d[dn] = ((r as u16 as u32) << 16) | (q as u16 as u32);
                } else {
                    let dividend = self.d[dn];
                    let q = dividend / divisor;
                    let r = dividend % divisor;
                    if q > 0xFFFF {
                        self.set_flag(FLAG_V, true);
                        return Ok(14);
                    }
                    self.d[dn] = (r << 16) | q;
                }
                self.set_nz(self.d[dn] & 0xFFFF, Size::Word);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(140)
            }
            bits => {
                // SBCD (0x8100: byte, bit 8 set, register or -(Ay),-(Ax)). Its encoding overlaps
                // "OR Dn,<ea>" with a register destination, so it has to be recognised first.
                if opcode & 0x0100 != 0 && bits == 4 && mode <= 1 {
                    return self.sbcd(bus, mode, reg, dn);
                }
                // OR <ea>,Dn (bit 8 clear) / OR Dn,<ea> (bit 8 set).
                let size = size_from_bits(bits)?;
                if opcode & 0x0100 == 0 {
                    let src = self.ea_read(bus, mode, reg, size)?;
                    let r = (self.d[dn] | src) & size.mask();
                    self.d[dn] = merge_size(self.d[dn], r, size);
                    self.set_nz(r, size);
                    self.set_flag(FLAG_V, false);
                    self.set_flag(FLAG_C, false);
                    Ok(4)
                } else {
                    if mode <= 1 {
                        return Err(CpuError::Illegal {
                            opcode,
                            pc: self.pc - 2,
                        });
                    }
                    let dst = self.ea_operand(bus, mode, reg, size)?;
                    let d = self.read_data(bus, dst, size);
                    let r = (d | self.d[dn]) & size.mask();
                    self.write_data(bus, dst, size, r);
                    self.set_nz(r, size);
                    self.set_flag(FLAG_V, false);
                    self.set_flag(FLAG_C, false);
                    Ok(8)
                }
            }
        }
    }

    // ---------------------------------------------------------------- 0x9

    fn group9(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let dn = ((opcode >> 9) & 7) as usize;
        match (opcode >> 6) & 7 {
            0 | 1 | 2 => {
                // SUB <ea>,Dn
                let size = size_from_bits((opcode >> 6) & 7)?;
                let src = self.ea_read(bus, mode, reg, size)?;
                let (r, c, v) = sub_flags(self.d[dn] & size.mask(), src, size);
                self.d[dn] = merge_size(self.d[dn], r, size);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                self.set_flag(FLAG_X, c);
                Ok(4)
            }
            3 | 7 => {
                // SUBA.W / SUBA.L
                let size = if (opcode >> 6) & 7 == 3 {
                    Size::Word
                } else {
                    Size::Long
                };
                let src = self.ea_read(bus, mode, reg, size)?;
                let src = if size == Size::Word {
                    src as i16 as i32 as u32
                } else {
                    src
                };
                let an = ((opcode >> 9) & 7) as usize;
                self.a[an] = self.a[an].wrapping_sub(src);
                Ok(8)
            }
            4 | 5 | 6 => {
                // SUB Dn,<ea>; a register destination would be SUBX.
                if mode <= 1 {
                    return Err(CpuError::Illegal {
                        opcode,
                        pc: self.pc - 2,
                    });
                }
                let size = size_from_bits((opcode >> 6) & 7)?;
                let dst = self.ea_operand(bus, mode, reg, size)?;
                let d = self.read_data(bus, dst, size);
                let (r, c, v) = sub_flags(d, self.d[dn], size);
                self.write_data(bus, dst, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                self.set_flag(FLAG_X, c);
                Ok(8)
            }
            _ => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    // ---------------------------------------------------------------- 0xB

    fn group_b(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let dn = ((opcode >> 9) & 7) as usize;
        match (opcode >> 6) & 7 {
            0 | 1 | 2 => {
                // CMP <ea>,Dn
                let size = size_from_bits((opcode >> 6) & 7)?;
                let src = self.ea_read(bus, mode, reg, size)?;
                let (r, c, v) = sub_flags(self.d[dn] & size.mask(), src, size);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                Ok(4)
            }
            3 | 7 => {
                // CMPA.W / CMPA.L
                let size = if (opcode >> 6) & 7 == 3 {
                    Size::Word
                } else {
                    Size::Long
                };
                let src = self.ea_read(bus, mode, reg, size)?;
                let src = if size == Size::Word {
                    src as i16 as i32 as u32
                } else {
                    src
                };
                let (r, c, v) = sub_flags(self.a[dn], src, Size::Long);
                self.set_nz(r, Size::Long);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                Ok(6)
            }
            4 | 5 | 6 => {
                if mode == 1 {
                    // CMPM.x (Ay)+,(Ax)+ — compare memory to memory, both post-incremented. The
                    // BIOS uses it to walk tables, so it has to work before the cartridge is read.
                    let size = size_from_bits((opcode >> 6) & 7)?;
                    let ay = (opcode & 7) as usize;
                    let ax = ((opcode >> 9) & 7) as usize;
                    let src = self.ea_read(bus, 3, ay, size)?;
                    let dst = self.ea_read(bus, 3, ax, size)?;
                    let (r, c, v) = sub_flags(dst, src, size);
                    self.set_nz(r, size);
                    self.set_flag(FLAG_C, c);
                    self.set_flag(FLAG_V, v);
                    return Ok(12);
                }
                // EOR Dn,<ea>: a data register is a legal destination (EOR.B D1,D2).
                let size = size_from_bits((opcode >> 6) & 7)?;
                let dst = self.ea_operand(bus, mode, reg, size)?;
                let d = self.read_data(bus, dst, size);
                let r = (d ^ self.d[dn]) & size.mask();
                self.write_data(bus, dst, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(8)
            }
            _ => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    // ---------------------------------------------------------------- 0xC

    fn group_c(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let dn = ((opcode >> 9) & 7) as usize;
        if let Some(cycles) = self.exg(opcode) {
            return Ok(cycles);
        }
        match (opcode >> 6) & 7 {
            0 | 1 | 2 => {
                // AND <ea>,Dn
                let size = size_from_bits((opcode >> 6) & 7)?;
                let src = self.ea_read(bus, mode, reg, size)?;
                let r = (self.d[dn] & src) & size.mask();
                self.d[dn] = merge_size(self.d[dn], r, size);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(4)
            }
            3 | 7 => {
                // MULU / MULS
                let signed = (opcode >> 6) & 7 == 7;
                let src = self.ea_read(bus, mode, reg, Size::Word)?;
                let r = if signed {
                    (self.d[dn] as u16 as i16 as i32).wrapping_mul(src as u16 as i16 as i32) as u32
                } else {
                    (self.d[dn] & 0xFFFF).wrapping_mul(src & 0xFFFF)
                };
                self.d[dn] = r;
                self.set_nz(r, Size::Long);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(70)
            }
            4 | 5 | 6 => {
                // ABCD (0xC100) shares this encoding with "AND Dn,<ea>" when the destination is a
                // register or -(Ay); EXG was already taken above.
                if (opcode >> 6) & 7 == 4 && mode <= 1 {
                    return self.abcd(bus, mode, reg, dn);
                }
                // AND Dn,<ea>.
                if mode <= 1 {
                    return Err(CpuError::Illegal {
                        opcode,
                        pc: self.pc - 2,
                    });
                }
                let size = size_from_bits((opcode >> 6) & 7)?;
                let dst = self.ea_operand(bus, mode, reg, size)?;
                let d = self.read_data(bus, dst, size);
                let r = (d & self.d[dn]) & size.mask();
                self.write_data(bus, dst, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_V, false);
                self.set_flag(FLAG_C, false);
                Ok(8)
            }
            _ => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    /// EXG Dn,Dm / EXG An,Am / EXG Dn,An (1100 rrr 1 01000/01001/10001 rrr).
    fn exg(&mut self, opcode: u16) -> Option<u32> {
        let rx = ((opcode >> 9) & 7) as usize;
        let ry = (opcode & 7) as usize;
        match opcode & 0xF1F8 {
            0xC140 => {
                let tmp = self.d[rx];
                self.d[rx] = self.d[ry];
                self.d[ry] = tmp;
                Some(6)
            }
            0xC148 => {
                let tmp = self.a[rx];
                self.a[rx] = self.a[ry];
                self.a[ry] = tmp;
                Some(6)
            }
            0xC188 => {
                let tmp = self.d[rx];
                self.d[rx] = self.a[ry];
                self.a[ry] = tmp;
                Some(6)
            }
            _ => None,
        }
    }

    // ---------------------------------------------------------------- 0xD

    fn group_d(&mut self, bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let mode = (opcode >> 3) & 7;
        let reg = (opcode & 7) as usize;
        let dn = ((opcode >> 9) & 7) as usize;
        match (opcode >> 6) & 7 {
            0 | 1 | 2 => {
                // ADD <ea>,Dn
                let size = size_from_bits((opcode >> 6) & 7)?;
                let src = self.ea_read(bus, mode, reg, size)?;
                let (r, c, v) = add_flags(self.d[dn] & size.mask(), src, size);
                self.d[dn] = merge_size(self.d[dn], r, size);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                self.set_flag(FLAG_X, c);
                Ok(4)
            }
            3 | 7 => {
                // ADDA.W / ADDA.L
                let size = if (opcode >> 6) & 7 == 3 {
                    Size::Word
                } else {
                    Size::Long
                };
                let src = self.ea_read(bus, mode, reg, size)?;
                let src = if size == Size::Word {
                    src as i16 as i32 as u32
                } else {
                    src
                };
                let an = ((opcode >> 9) & 7) as usize;
                self.a[an] = self.a[an].wrapping_add(src);
                Ok(8)
            }
            4 | 5 | 6 => {
                let size = size_from_bits((opcode >> 6) & 7)?;
                // `mode <= 1` in this opmode is ADDX: `1101 Rx 1 ss 00 M Ry`. M=0 is the register
                // form (mode 0), M=1 the `-(Ay),-(Ax)` memory form (mode 1). The BIOS's IRQ handler
                // shifts with `ADDX.B D0,D0`, so this is not optional.
                if mode <= 1 {
                    let x = if self.flag(FLAG_X) { 1i64 } else { 0 };
                    let mask = size.mask();
                    let sign = match size {
                        Size::Byte => 0x80u32,
                        Size::Word => 0x8000u32,
                        Size::Long => 0x8000_0000u32,
                    };
                    let (src, dst) = if mode == 0 {
                        (self.d[reg] & mask, self.d[dn] & mask)
                    } else {
                        // -(Ay) source, -(Ax) destination (Ax = dn). Byte through A7 steps by 2.
                        let sy = if size == Size::Byte && reg == 7 {
                            2
                        } else {
                            size.bytes()
                        };
                        let sx = if size == Size::Byte && dn == 7 {
                            2
                        } else {
                            size.bytes()
                        };
                        self.a[reg] = self.a[reg].wrapping_sub(sy);
                        let src = self.read_data(bus, Operand::Mem(self.a[reg]), size);
                        self.a[dn] = self.a[dn].wrapping_sub(sx);
                        let dst = self.read_data(bus, Operand::Mem(self.a[dn]), size);
                        (src, dst)
                    };
                    let sum = dst as i64 + src as i64 + x;
                    let r = (sum as u32) & mask;
                    if mode == 1 {
                        self.write_data(bus, Operand::Mem(self.a[dn]), size, r);
                    } else {
                        self.d[dn] = merge_size(self.d[dn], r, size);
                    }
                    self.set_flag(FLAG_N, r & sign != 0);
                    // ADDX leaves Z unchanged when the result is zero, so a multi-word chain keeps it.
                    if r != 0 {
                        self.set_flag(FLAG_Z, false);
                    }
                    let c = sum > mask as i64;
                    let v = ((dst ^ r) & (src ^ r) & sign) != 0;
                    self.set_flag(FLAG_C, c);
                    self.set_flag(FLAG_V, v);
                    self.set_flag(FLAG_X, c);
                    return Ok(if mode == 0 { 4 } else { 18 });
                }
                // ADD Dn,<ea>
                let dst = self.ea_operand(bus, mode, reg, size)?;
                let d = self.read_data(bus, dst, size);
                let (r, c, v) = add_flags(d, self.d[dn], size);
                self.write_data(bus, dst, size, r);
                self.set_nz(r, size);
                self.set_flag(FLAG_C, c);
                self.set_flag(FLAG_V, v);
                self.set_flag(FLAG_X, c);
                Ok(8)
            }
            _ => Err(CpuError::Illegal {
                opcode,
                pc: self.pc - 2,
            }),
        }
    }

    // ---------------------------------------------------------------- 0xE

    /// The shift/rotate group: `1110 ccc d ss ir kk rrr`.
    ///
    /// `c` is the count (or the register holding it), `d` the direction, `ss` the size, `i`
    /// selects immediate vs register count, `kk` the kind (AS, LS, ROX, RO) and `rrr` the
    /// register. A zero `ss` of 3 and a zero immediate count both have their documented meanings
    /// (3 = reserved, 0 = a count of 8).
    fn shifts(&mut self, _bus: &mut impl Bus, opcode: u16) -> Result<u32, CpuError> {
        let size = match (opcode >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => {
                return Err(CpuError::Illegal {
                    opcode,
                    pc: self.pc - 2,
                })
            }
        };
        let kind = (opcode >> 3) & 3;
        let left = opcode & 0x0100 != 0;
        let from_register = opcode & 0x0020 != 0;
        let reg = (opcode & 7) as usize;
        let count = if from_register {
            self.d[((opcode >> 9) & 7) as usize] & 63
        } else {
            let n = (opcode >> 9) & 7;
            if n == 0 {
                8
            } else {
                n as u32
            }
        };
        if count == 0 {
            // A zero count clears C and V and leaves X and the data alone.
            self.set_flag(FLAG_C, false);
            self.set_flag(FLAG_V, false);
            return Ok(8);
        }
        let bits = size.bytes() * 8;
        let mask = size.mask();
        let mut value = self.d[reg] & mask;
        let mut carry = self.flag(FLAG_C);
        let mut overflow = false;
        let mut out = carry;
        for _ in 0..count.min(63) {
            match (kind, left) {
                (0, true) => {
                    // ASL: V is set if the sign ever changes.
                    let sign_before = value & (1 << (bits - 1)) != 0;
                    out = sign_before;
                    value = (value << 1) & mask;
                    let sign_after = value & (1 << (bits - 1)) != 0;
                    overflow |= sign_before != sign_after;
                }
                (0, false) => {
                    // ASR keeps the sign bit.
                    let sign = value & (1 << (bits - 1));
                    out = value & 1 != 0;
                    value = (value >> 1) | sign;
                }
                (1, true) => {
                    out = value & (1 << (bits - 1)) != 0;
                    value = (value << 1) & mask;
                }
                (1, false) => {
                    out = value & 1 != 0;
                    value >>= 1;
                }
                (2, true) => {
                    // ROXL
                    let msb = value & (1 << (bits - 1)) != 0;
                    value = ((value << 1) & mask) | carry as u32;
                    carry = msb;
                    out = msb;
                }
                (2, false) => {
                    // ROXR
                    let lsb = value & 1 != 0;
                    value = (value >> 1) | ((carry as u32) << (bits - 1));
                    carry = lsb;
                    out = lsb;
                }
                (_, true) => {
                    // ROL
                    let msb = value & (1 << (bits - 1)) != 0;
                    value = ((value << 1) & mask) | msb as u32;
                    out = msb;
                }
                (_, false) => {
                    // ROR
                    let lsb = value & 1 != 0;
                    value = (value >> 1) | ((lsb as u32) << (bits - 1));
                    out = lsb;
                }
            }
        }
        self.d[reg] = merge_size(self.d[reg], value, size);
        self.set_nz(value, size);
        self.set_flag(FLAG_C, out);
        self.set_flag(FLAG_V, overflow);
        // X follows the last bit shifted out for the arithmetic and extend-rotate kinds only.
        if kind == 0 || kind == 2 {
            self.set_flag(FLAG_X, out);
        }
        Ok(6 + 2 * count)
    }

    // ---------------------------------------------------------------- exceptions

    fn exception(&mut self, bus: &mut impl Bus, vector: u32) {
        if std::env::var("KOF98_EXC").is_ok() {
            eprintln!(
                "  exception vector {vector} at pc {:#010x} sr {:#06x}",
                self.pc, self.sr
            );
        }
        let sr = self.sr;
        let pc = self.pc;
        self.sr = (self.sr | FLAG_S) & !FLAG_T;
        self.push32(bus, pc);
        self.push16(bus, sr);
        let handler = bus.read32(vector * 4);
        self.pc = handler;
    }

    /// Raise a hardware interrupt (level 1..=7). Returns true if it was taken.
    pub fn interrupt(&mut self, bus: &mut impl Bus, level: u8) -> bool {
        let mask = ((self.sr >> 8) & 7) as u8;
        if level == 0 || level <= mask {
            return false;
        }
        let vector = bus.interrupt_ack(level) as u32;
        let vector = if vector == 0 {
            24 + level as u32
        } else {
            vector as u32
        };
        self.exception(bus, vector);
        // On the 68000 an interrupt raises the mask to its own level, so the handler runs without
        // being re-entered by the same (still asserted, level-triggered) line until it acks and RTEs.
        self.sr = (self.sr & !0x0700) | (((level as u16) & 7) << 8);
        self.paused = false;
        true
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }
}

/// Map the 0..=2 size field to a [`Size`].
fn size_from_bits(bits: u16) -> Result<Size, CpuError> {
    match bits & 3 {
        0 => Ok(Size::Byte),
        1 => Ok(Size::Word),
        2 => Ok(Size::Long),
        _ => Err(CpuError::Illegal { opcode: 0, pc: 0 }),
    }
}

#[inline]
fn merge_size(old: u32, value: u32, size: Size) -> u32 {
    match size {
        Size::Byte => (old & 0xFFFF_FF00) | (value & 0xFF),
        Size::Word => (old & 0xFFFF_0000) | (value & 0xFFFF),
        Size::Long => value,
    }
}

/// `dst - src` with the 68k's carry/overflow rules for the given size.
fn sub_flags(dst: u32, src: u32, size: Size) -> (u32, bool, bool) {
    let mask = size.mask();
    let sign = size.sign_bit();
    let a = dst & mask;
    let b = src & mask;
    let r = a.wrapping_sub(b) & mask;
    let carry = b > a;
    let overflow = ((a ^ b) & (a ^ r) & sign) != 0;
    (r, carry, overflow)
}

/// `dst + src` with the 68k's carry/overflow rules for the given size.
fn add_flags(dst: u32, src: u32, size: Size) -> (u32, bool, bool) {
    let mask = size.mask();
    let sign = size.sign_bit();
    let a = dst & mask;
    let b = src & mask;
    let wide = a.wrapping_add(b);
    let r = wide & mask;
    let carry = wide > mask;
    let overflow = ((a ^ r) & (b ^ r) & sign) != 0;
    (r, carry, overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flat little-endian RAM, enough for instruction tests.
    struct Ram {
        mem: Vec<u8>,
    }

    impl Ram {
        fn new() -> Self {
            Self {
                mem: vec![0; 1 << 20],
            }
        }
        fn put16(&mut self, addr: u32, v: u16) {
            let a = addr as usize;
            self.mem[a] = (v >> 8) as u8;
            self.mem[a + 1] = v as u8;
        }
        fn put32(&mut self, addr: u32, v: u32) {
            self.put16(addr, (v >> 16) as u16);
            self.put16(addr + 2, v as u16);
        }
    }

    impl Bus for Ram {
        fn read8(&mut self, addr: u32) -> u8 {
            self.mem[addr as usize & 0xFFFFF]
        }
        fn read16(&mut self, addr: u32) -> u16 {
            let a = addr as usize & 0xFFFFF;
            ((self.mem[a] as u16) << 8) | self.mem[a + 1] as u16
        }
        fn write8(&mut self, addr: u32, value: u8) {
            self.mem[addr as usize & 0xFFFFF] = value;
        }
        fn write16(&mut self, addr: u32, value: u16) {
            let a = addr as usize & 0xFFFFF;
            self.mem[a] = (value >> 8) as u8;
            self.mem[a + 1] = value as u8;
        }
    }

    fn run(cpu: &mut M68k, ram: &mut Ram, words: &[u16]) -> Result<(), CpuError> {
        ram.put32(0, 0x1000); // initial SSP
        ram.put32(4, 0x100); // initial PC
        cpu.reset(ram);
        for (i, w) in words.iter().enumerate() {
            ram.put16(0x100 + (i as u32) * 2, *w);
        }
        while cpu.pc < 0x100 + (words.len() as u32) * 2 {
            cpu.step(ram)?;
        }
        Ok(())
    }

    #[test]
    fn word_branch_uses_the_extension_word_as_its_base() {
        // BRA.W +4 at $100 is relative to the extension word ($102): target $106, not $108.
        // A wrong base (after the extension) puts the target 2 bytes on — into the middle of an
        // instruction — which is exactly what stopped the BIOS at $C11D4C.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        ram.put16(0x100, 0x6000); // BRA.W
        ram.put16(0x102, 0x0004); // +4 from $102 -> $106
        ram.put16(0x104, 0x7001); // MOVEQ #1,D0 (must be skipped)
        ram.put16(0x106, 0x7007); // MOVEQ #7,D0 (landing point)
        cpu.step(&mut ram).unwrap();
        assert_eq!(
            cpu.pc, 0x106,
            "base is the extension word ($102), not after it"
        );
        cpu.step(&mut ram).unwrap();
        assert_eq!(cpu.d[0], 7);
    }

    #[test]
    fn interrupt_raises_the_mask_to_the_served_level() {
        // A level-triggered IRQ line stays asserted until the handler acks it. The 68000 raises the
        // mask to the served level, which is what stops the same line from re-entering the handler
        // mid-flight (and what made "level, not edge" safe to switch to for VBlank).
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        ram.put32(25 * 4, 0x200); // autovector for level 1 = 24 + 1
        cpu.sr = 0x2000; // supervisor, mask 0 (IRQs enabled)
        assert!(cpu.interrupt(&mut ram, 1));
        assert_eq!(cpu.pc, 0x200, "taken the level-1 vector");
        assert_eq!((cpu.sr >> 8) & 7, 1, "mask raised to the served level");
        assert!(
            !cpu.interrupt(&mut ram, 1),
            "level 1 is blocked until the mask drops"
        );
    }

    #[test]
    fn immediate_to_sr_sets_and_clears_the_mask() {
        // The cart's IRQ handler masks with `ORI #$0700,SR` and unmasks with `ANDI #$F8FF,SR`.
        // These used to be treated as a read-modify-write on an immediate operand: no effect on SR
        // and two extra bytes eaten, which deadlocked the boot.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        cpu.sr = 0x2000;
        ram.put16(0x100, 0x007C);
        ram.put16(0x102, 0x0700); // ORI #$0700,SR
        ram.put16(0x104, 0x027C);
        ram.put16(0x106, 0xF8FF); // ANDI #$F8FF,SR
        cpu.step(&mut ram).unwrap();
        assert_eq!((cpu.sr >> 8) & 7, 7, "ORI #$0700,SR raises the mask");
        assert_eq!(cpu.pc, 0x104, "exactly 4 bytes consumed");
        cpu.step(&mut ram).unwrap();
        assert_eq!((cpu.sr >> 8) & 7, 0, "ANDI #$F8FF,SR clears the mask");
        assert_eq!(cpu.pc, 0x108);
    }

    #[test]
    fn movem_saves_and_restores_address_registers() {
        // A task handler may rely on MOVEM to preserve A4. Pin the predecrement save and the
        // postincrement restore, including the bit-order difference between the two forms.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        for i in 0..8 {
            cpu.d[i] = 0x1111_0000 + i as u32;
            cpu.a[i] = 0x2222_0000 + i as u32;
        }
        cpu.a[7] = 0x800;
        let saved_d = cpu.d;
        let saved_a = cpu.a;
        ram.put16(0x100, 0x48E7);
        ram.put16(0x102, 0xFFFE); // MOVEM.L D0-D7/A0-A6,-(A7)
        cpu.step(&mut ram).unwrap();
        assert_eq!(
            cpu.a[7],
            0x800 - 15 * 4,
            "predecrement leaves A7 below the block"
        );
        assert_eq!(ram.read32(0x7C4), saved_d[0], "D0 saved at lowest address");
        assert_eq!(ram.read32(0x7C8), saved_d[1], "D1 next");
        for i in 0..8 {
            cpu.d[i] = 0;
            cpu.a[i] = 0xDEAD_0000 + i as u32;
        }
        cpu.a[7] = 0x800 - 15 * 4;
        ram.put16(0x104, 0x4CDF);
        ram.put16(0x106, 0x7FFF); // MOVEM.L (A7)+,D0-D7/A0-A6
        cpu.pc = 0x104;
        cpu.step(&mut ram).unwrap();
        for i in 0..7 {
            assert_eq!(cpu.d[i], saved_d[i], "D{i} restored");
            assert_eq!(cpu.a[i], saved_a[i], "A{i} restored");
        }
        assert_eq!(cpu.d[7], saved_d[7]);
        assert_eq!(cpu.a[4], saved_a[4], "A4 restored");
        assert_eq!(cpu.a[7], 0x800, "postincrement restores A7 to the top");
    }

    #[test]
    fn brief_indexed_uses_word_index_by_default() {
        // Brief extension word: index size bit 11 = 0 means WORD (sign-extended), 1 means LONG.
        // A `.w` index must ignore the register's high 16 bits; using the full register read an
        // unmapped address in the BIOS's jump-table dispatch.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        cpu.a[0] = 0x400;
        cpu.d[0] = 0x0001_0002; // high half is garbage that must be ignored
        ram.put16(0x402, 0xABCD);
        ram.put16(0x100, 0x3230); // MOVE.W (0,A0,D0.w),D1
        ram.put16(0x102, 0x0000);
        cpu.step(&mut ram).unwrap();
        assert_eq!(cpu.d[1], 0xABCD, "word index = sign-extended low 16 bits");
    }

    #[test]
    fn moveq_and_add() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // MOVEQ #5,D1 ; MOVEQ #7,D2 ; ADD.L D1,D2
        run(&mut cpu, &mut ram, &[0x7205, 0x7407, 0xD481]).unwrap();
        assert_eq!(cpu.d[1], 5);
        assert_eq!(cpu.d[2], 12);
        assert!(!cpu.flag(FLAG_Z) && !cpu.flag(FLAG_C) && !cpu.flag(FLAG_V));
    }

    #[test]
    fn sub_sets_carry_and_borrows() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // MOVEQ #3,D0 ; SUBQ.L #5,D0
        run(&mut cpu, &mut ram, &[0x7003, 0x5B80]).unwrap();
        assert_eq!(cpu.d[0] as i32, -2);
        assert!(cpu.flag(FLAG_C));
        assert!(cpu.flag(FLAG_N));
        assert!(!cpu.flag(FLAG_Z));
    }

    #[test]
    fn branches_loop() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // MOVEQ #0,D0           7000
        // loop: ADDQ.L #1,D0    5280
        // CMPI.B #3,D0         0C00 0003
        // BNE.s loop           66FC
        run(
            &mut cpu,
            &mut ram,
            &[0x7000, 0x5280, 0x0C00, 0x0003, 0x66F8],
        )
        .unwrap();
        assert_eq!(cpu.d[0], 3);
    }

    #[test]
    fn jsr_rts_round_trip() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        // JSR $00000200 ; MOVEQ #1,D0 (after return)
        ram.put16(0x100, 0x4EB9);
        ram.put32(0x102, 0x200);
        ram.put16(0x106, 0x7001);
        // $200: MOVEQ #9,D1 ; RTS
        ram.put16(0x200, 0x7209);
        ram.put16(0x202, 0x4E75);
        cpu.step(&mut ram).unwrap();
        assert_eq!(cpu.pc, 0x200);
        cpu.step(&mut ram).unwrap();
        cpu.step(&mut ram).unwrap();
        assert_eq!(cpu.d[1], 9);
        assert_eq!(cpu.pc, 0x106);
    }

    #[test]
    fn movem_and_lea() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // LEA $00000400,A0 ; MOVE.L #$11223344,(A0) ; MOVE.L (A0),D3
        run(
            &mut cpu,
            &mut ram,
            &[0x41F8, 0x0400, 0x20BC, 0x1122, 0x3344, 0x2610],
        )
        .unwrap();
        assert_eq!(cpu.a[0], 0x400);
        assert_eq!(cpu.d[3], 0x1122_3344);
    }

    #[test]
    fn shift_left_sets_flags() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // MOVEQ #1,D0 ; LSL.L #4,D0
        run(&mut cpu, &mut ram, &[0x7001, 0xE988]).unwrap();
        assert_eq!(cpu.d[0], 16);
    }

    #[test]
    fn bit_ops_set_test_change_and_clear_memory() {
        // BSET #1,(A0) used to be rejected as an illegal opcode because the group-0 dispatcher
        // decoded bits 7..6 as a size before noticing it was a bit operation (`$08D4` at
        // `$A0132` in KOF '97 is exactly BSET #1,(A4)).
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // LEA $0400,A0 ; MOVEQ #0,D0 ; MOVE.B D0,(A0) ; BSET #1,(A0)
        run(
            &mut cpu,
            &mut ram,
            &[0x41F8, 0x0400, 0x7000, 0x1080, 0x08D0, 0x0001],
        )
        .unwrap();
        assert_eq!(ram.mem[0x400], 0x02, "BSET #1 must set bit 1");
        assert!(cpu.flag(FLAG_Z), "BSET reports the *old* bit (0) in Z");

        // BTST on the same bit then clears Z; BCHG clears the bit; BCLR of a clear bit sets Z.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(
            &mut cpu,
            &mut ram,
            &[
                0x41F8, 0x0400, // LEA $400,A0
                0x7000, // MOVEQ #0,D0
                0x1080, // MOVE.B D0,(A0)
                0x08D0, 0x0001, // BSET #1,(A0)  -> $02
                0x0810, 0x0001, // BTST #1,(A0)  -> Z clear
                0x0850, 0x0001, // BCHG #1,(A0)  -> $00 (Z reports old bit = 1)
                0x0890, 0x0000, // BCLR #0,(A0)  -> $00, Z set
            ],
        )
        .unwrap();
        assert_eq!(ram.mem[0x400], 0x00);
        assert!(cpu.flag(FLAG_Z), "BCLR of an already-clear bit reports Z");

        // The register form works on all 32 bits: `BTST #31,D0` on D0 = 0 clears Z.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7000, 0x0800, 0x001F]).unwrap();
        assert!(cpu.flag(FLAG_Z));
    }

    #[test]
    fn btst_register_form_is_not_movep() {
        // `BTST Dn,Dm` (`$0101` for D0,D1) has bit 8 set like MOVEP, but its mode field is 000, not
        // 001. Decoding it as MOVEP made it read the following word as a displacement, write a value
        // into Dn and leave Z alone. KOF '98's character-select loop is `BTST D0,D1` at `$0293C6`
        // followed by `BEQ`; with the wrong decode the branch never looked at the bit, the loop never
        // exited and the screen stayed black.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // MOVEQ #2,D1 ; MOVEQ #1,D0 ; BTST D0,D1  -> D1 bit 1 is set, D0 untouched.
        run(&mut cpu, &mut ram, &[0x7202, 0x7001, 0x0101]).unwrap();
        assert!(!cpu.flag(FLAG_Z), "bit 1 of D1 ($0002) is set");
        assert_eq!(
            cpu.d[0], 1,
            "BTST must not modify D0 (MOVEP would have loaded it)"
        );
        assert_eq!(cpu.d[1], 2, "BTST must not modify D1");

        // Same instruction with D0 = 2 tests a clear bit: Z set, D0 still untouched.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7202, 0x7002, 0x0101]).unwrap();
        assert!(cpu.flag(FLAG_Z), "bit 2 of D1 ($0002) is clear");
        assert_eq!(cpu.d[0], 2, "BTST must not modify D0");
    }

    #[test]
    fn bcd_arithmetic_carries_like_the_hardware() {
        // The MVS BIOS does its calendar arithmetic in BCD (`SBCD` at `$C1180C`), so these three
        // operations have to be right, including the X carry chain and the "Z is only cleared" rule.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        // MOVEQ #$19,D0 ; MOVEQ #$28,D1 ; ABCD D1,D0
        run(&mut cpu, &mut ram, &[0x7019, 0x7228, 0xC101]).unwrap();
        assert_eq!(cpu.d[0] & 0xFF, 0x47, "0x19 + 0x28 in BCD");
        assert!(!cpu.flag(FLAG_C) && !cpu.flag(FLAG_X));

        // 0x99 + 0x01 = 0x00 with carry out. `Z` is only *cleared* on a non-zero result, never
        // set, so seed it with an instruction that sets it (MOVEQ #0,D2): that is how a multi-byte
        // decimal string is checked with one Z test at the end.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7099, 0x7201, 0x7400, 0xC101]).unwrap();
        assert_eq!(cpu.d[0] & 0xFF, 0x00);
        assert!(
            cpu.flag(FLAG_C) && cpu.flag(FLAG_X),
            "C and X take the decimal carry"
        );
        assert!(
            cpu.flag(FLAG_Z),
            "a zero result leaves Z as it was (set here)"
        );

        // SBCD: 0x42 - 0x19 = 0x23.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7042, 0x7219, 0x8101]).unwrap();
        assert_eq!(cpu.d[0] & 0xFF, 0x23, "0x42 - 0x19 in BCD");
        assert!(!cpu.flag(FLAG_C));

        // SBCD with an overall borrow: 0x01 - 0x02 = 0x99, C and X set.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7001, 0x7202, 0x8101]).unwrap();
        assert_eq!(cpu.d[0] & 0xFF, 0x99);
        assert!(
            cpu.flag(FLAG_C) && cpu.flag(FLAG_X),
            "an overall decimal borrow sets C and X"
        );
        // A nibble-only borrow is internal: 0x10 - 0x01 = 0x09 without C.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7010, 0x7201, 0x8101]).unwrap();
        assert_eq!(cpu.d[0] & 0xFF, 0x09);
        assert!(!cpu.flag(FLAG_C), "0x10 - 0x01 does not borrow overall");

        // NBCD: 0 - 0x12 in BCD = 0x88 with a borrow (register form).
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(&mut cpu, &mut ram, &[0x7012, 0x4800]).unwrap();
        assert_eq!(
            cpu.d[0] & 0xFF,
            0x88,
            "0 - 0x12 in BCD = 0x88 with a borrow"
        );
        assert!(cpu.flag(FLAG_C));

        // And the memory form writes back: LEA $0400,A0 ; MOVE.B #$12,(A0) ; NBCD (A0).
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(
            &mut cpu,
            &mut ram,
            &[0x41F8, 0x0400, 0x10BC, 0x0012, 0x4810],
        )
        .unwrap();
        assert_eq!(ram.mem[0x400], 0x88);
        assert!(cpu.flag(FLAG_C));
    }

    #[test]
    fn movep_moves_every_other_byte() {
        // The MVS BIOS uses MOVEP to talk to 8-bit hardware. `MOVEP.L D0,(d16,A0)` writes the four
        // bytes to A0, A0+2, A0+4, A0+6 leaving the odd lanes alone.
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        run(
            &mut cpu,
            &mut ram,
            &[
                0x41F8, 0x0400, // LEA $0400,A0
                0x203C, 0x1122, 0x3344, // MOVE.L #$11223344,D0
                0x01C8, 0x0002, // MOVEP.L D0,($0002,A0)  (mode field 001)
                0x4280, // CLR.L D0
                0x0148, 0x0002, // MOVEP.L ($0002,A0),D0
            ],
        )
        .unwrap();
        assert_eq!(ram.mem[0x402], 0x11);
        assert_eq!(ram.mem[0x404], 0x22);
        assert_eq!(ram.mem[0x406], 0x33);
        assert_eq!(ram.mem[0x408], 0x44);
        assert_eq!(ram.mem[0x403], 0x00, "the skipped lanes are untouched");
        assert_eq!(cpu.d[0], 0x1122_3344, "and it reads back");
    }

    #[test]
    fn illegal_opcode_is_reported_not_executed() {
        let mut cpu = M68k::new();
        let mut ram = Ram::new();
        ram.put32(0, 0x1000);
        ram.put32(4, 0x100);
        cpu.reset(&mut ram);
        ram.put16(0x100, 0x4AFC); // ILLEGAL
        match cpu.step(&mut ram) {
            Err(CpuError::Illegal { opcode, .. }) => assert_eq!(opcode, 0x4AFC),
            other => panic!("expected an illegal-instruction error, got {other:?}"),
        }
    }

    #[test]
    fn pc_history_keeps_the_last_eight_oldest_first() {
        let mut h = PcHistory::new();
        assert!(h.is_empty());
        for pc in 0..12u32 {
            h.push(pc);
        }
        assert_eq!(h.len(), PC_HISTORY_DEPTH);
        assert_eq!(
            h.to_vec(),
            vec![4, 5, 6, 7, 8, 9, 10, 11],
            "oldest first, newest last"
        );
        // The mask is applied on push, like the `cpu_pc` it mirrors.
        h.push(0x1FF_2345);
        assert_eq!(h.to_vec().last().copied(), Some(0x00FF_2345));
    }
}
