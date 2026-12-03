#!/usr/bin/env python3
"""A small Motorola 68000 disassembler, for reading the MVS BIOS.

Analysis only: this never enters the Rust build or the runtime. It exists because "the BIOS decided
not to start the cartridge" has to be read out of the code, and hand-decoding a hex dump is where
misreadings come from.

    python3 scripts/dis68k.py <bios-file> <hex-start> [byte-count]

MVS ROMs are stored byte-swapped, so words are swapped before decoding.
"""
import sys

SIZES = {0: "b", 1: "w", 2: "l"}
CONDS = ["T", "F", "HI", "LS", "CC", "CS", "NE", "EQ", "VC", "VS", "PL", "MI", "GE", "LT", "GT", "LE"]


class Dis:
    def __init__(self, data):
        self.d = data
        self.base = 0xC00000

    def word(self, a):
        off = a - self.base
        if off < 0 or off + 1 >= len(self.d):
            return 0
        return (self.d[off] << 8) | self.d[off + 1]

    def long(self, a):
        return (self.word(a) << 16) | self.word(a + 2)

    def ea(self, mode, reg, size, pc):
        """(text, extra bytes consumed by the extension words)."""
        if mode == 0:
            return f"D{reg}", 0
        if mode == 1:
            return f"A{reg}", 0
        if mode == 2:
            return f"(A{reg})", 0
        if mode == 3:
            return f"(A{reg})+", 0
        if mode == 4:
            return f"-(A{reg})", 0
        if mode == 5:
            d = self.word(pc)
            d = d if d < 0x8000 else d - 0x10000
            return f"({d},A{reg})", 2
        if mode == 6:
            ext = self.word(pc)
            d = ext & 0xFF
            d = d if d < 0x80 else d - 0x100
            return f"({d},A{reg},D{(ext >> 12) & 7})", 2
        if reg == 0:
            return f"(${self.word(pc):04x}).w", 2
        if reg == 1:
            return f"(${self.long(pc):08x}).l", 4
        if reg == 2:
            d = self.word(pc)
            d = d if d < 0x8000 else d - 0x10000
            return f"(${pc + d & 0xFFFFFF:06x},PC)", 2
        if reg == 3:
            ext = self.word(pc)
            d = ext & 0xFF
            d = d if d < 0x80 else d - 0x100
            return f"(${pc + d & 0xFFFFFF:06x},PC,D{(ext >> 12) & 7})", 2
        if reg == 4:
            if size == "l":
                return f"#${self.long(pc):08x}", 4
            if size == "w":
                return f"#${self.word(pc):04x}", 2
            return f"#${self.word(pc) & 0xFF:02x}", 2
        return "?", 0

    def one(self, a):
        op = self.word(a)
        pc = a + 2
        hi = op >> 12
        # $XXX eee rrr: every group uses the same two fields, so decode them once.
        mode, reg = (op >> 3) & 7, op & 7

        if hi == 0:
            kind = (op >> 9) & 7
            size = SIZES.get((op >> 6) & 3, "?")
            if size == "?":
                return f"dc.w ${op:04x}", 2
            mode, reg = (op >> 3) & 7, op & 7
            imm_names = {0: "ORI", 1: "ANDI", 2: "SUBI", 3: "ADDI", 5: "EORI", 6: "CMPI"}
            if kind in imm_names:
                imm_n = 4 if size == "l" else 2
                imm = self.long(pc) if size == "l" else (self.word(pc) & (0xFF if size == "b" else 0xFFFF))
                dst, n = self.ea(mode, reg, size, pc + imm_n)
                width = 8 if size == "l" else (2 if size == "b" else 4)
                return f"{imm_names[kind]}.{size} #${imm:0{width}x},{dst}", 2 + imm_n + n
            if kind == 4:
                sub = (op >> 6) & 3
                names = {0: "BTST", 1: "BCHG", 2: "BCLR", 3: "BSET"}
                if op & 0x0100:
                    dst, n = self.ea(mode, reg, "b", pc)
                    return f"{names[sub]} D{(op >> 9) & 7},{dst}", 2 + n
                bit = self.word(pc) & 0xFF
                dst, n = self.ea(mode, reg, "b", pc + 2)
                return f"{names[sub]} #${bit:02x},{dst}", 4 + n
            return f"dc.w ${op:04x}", 2

        if hi in (1, 2, 3):
            size = {1: "b", 2: "l", 3: "w"}[hi]
            sm, sr = (op >> 3) & 7, op & 7
            dm, dr = (op >> 6) & 7, (op >> 9) & 7
            src, n1 = self.ea(sm, sr, size, pc)
            dst, n2 = self.ea(dm, dr, size, pc + n1)
            return f"MOVE.{size} {src},{dst}", 2 + n1 + n2

        if hi == 4:
            mode, reg = (op >> 3) & 7, op & 7
            size = SIZES.get((op >> 6) & 3, "?")
            sub = (op >> 9) & 7
            single = {0: "NEGX", 1: "CLR", 2: "NEG", 3: "NOT", 5: "TST"}
            if sub in single and size != "?":
                dst, n = self.ea(mode, reg, size, pc)
                return f"{single[sub]}.{size} {dst}", 2 + n
            if op == 0x4E71:
                return "NOP", 2
            if op == 0x4E70:
                return "RESET", 2
            if op == 0x4E73:
                return "RTE", 2
            if op == 0x4E75:
                return "RTS", 2
            if op == 0x4E76:
                return "TRAPV", 2
            if op == 0x4E77:
                return "RTR", 2
            if op == 0x4E72:
                return f"STOP #${self.word(pc):04x}", 4
            if (op & 0xFFF0) == 0x4E50:
                return f"LINK A{op & 7},#${self.word(pc):04x}", 4
            if (op & 0xFFF8) == 0x4E58:
                return f"UNLK A{op & 7}", 2
            if (op & 0xFFF0) == 0x4E60:
                return f"MOVE A{op & 7},USP" if op & 8 else f"MOVE USP,A{op & 7}", 2
            if (op & 0xFFC0) == 0x4E40:
                return f"TRAP #{op & 0xF}", 2
            if (op & 0xFFC0) == 0x4E80:
                dst, n = self.ea(mode, reg, "l", pc)
                return f"JSR {dst}", 2 + n
            if (op & 0xFFC0) == 0x4EC0:
                dst, n = self.ea(mode, reg, "l", pc)
                return f"JMP {dst}", 2 + n
            if (op & 0xF1C0) == 0x41C0:
                dst, n = self.ea(mode, reg, "l", pc)
                return f"LEA {dst},A{(op >> 9) & 7}", 2 + n
            if (op & 0xFFC0) == 0x4840:
                dst, n = self.ea(mode, reg, "l", pc)
                return f"PEA {dst}", 2 + n
            if (op & 0xFFC0) == 0x40C0:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"MOVE SR,{dst}", 2 + n
            if (op & 0xFFC0) == 0x44C0:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"MOVE {dst},CCR", 2 + n
            if (op & 0xFFC0) == 0x46C0:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"MOVE {dst},SR", 2 + n
            if (op & 0xFFF8) == 0x4840:
                return f"SWAP D{op & 7}", 2
            if (op & 0xFFF8) == 0x4880:
                return f"EXT.w D{op & 7}", 2
            if (op & 0xFFF8) == 0x48C0:
                return f"EXT.l D{op & 7}", 2
            if (op & 0xFB80) == 0x4880:
                mask = self.word(pc)
                dst, n = self.ea(mode, reg, "w", pc + 2)
                return f"MOVEM.{size} #${mask:04x},{dst}", 4 + n
            if (op & 0xFF80) == 0x48C0:
                mask = self.word(pc)
                dst, n = self.ea(mode, reg, "l", pc + 2)
                return f"MOVEM.{size} {dst},#${mask:04x}", 4 + n
            return f"dc.w ${op:04x}", 2

        if hi == 5:
            cond = (op >> 8) & 0xF
            data = (op >> 9) & 7
            size = SIZES.get((op >> 6) & 3, "?")
            if (op >> 6) & 3 == 3:
                if mode == 1:
                    d = self.word(pc)
                    d = d if d < 0x8000 else d - 0x10000
                    return f"DB{CONDS[cond]} D{reg},${(pc + d) & 0xFFFFFF:06x}", 4
                dst, n = self.ea(mode, reg, "b", pc)
                return f"S{CONDS[cond]} {dst}", 2 + n
            if size == "?":
                return f"dc.w ${op:04x}", 2
            cnt = data if data else 8
            dst, n = self.ea(mode, reg, size, pc)
            return f"{'SUBQ' if op & 0x0100 else 'ADDQ'}.{size} #{cnt},{dst}", 2 + n

        if hi == 6:
            cond = (op >> 8) & 0xF
            d = op & 0xFF
            if d == 0:
                d = self.word(pc)
                d = d if d < 0x8000 else d - 0x10000
                n = 4
                base = pc + 2
            else:
                d = d if d < 0x80 else d - 0x100
                n = 2
                base = pc
            names = ["BRA", "BSR", "BHI", "BLS", "BCC", "BCS", "BNE", "BEQ",
                     "BVC", "BVS", "BPL", "BMI", "BGE", "BLT", "BGT", "BLE"]
            return f"{names[cond]} ${(base + d) & 0xFFFFFF:06x}", n

        if hi == 7:
            imm = op & 0xFF
            imm = imm if imm < 0x80 else imm - 0x100
            return f"MOVEQ #{imm},D{(op >> 9) & 7}", 2

        if hi in (8, 9, 0xB, 0xC, 0xD):
            return self.alu(op, pc, hi, mode, reg)

        if hi == 0xE:
            kind = (op >> 3) & 3
            left = op & 0x0100
            size = SIZES.get((op >> 6) & 3, "?")
            if size == "?":
                return f"dc.w ${op:04x}", 2
            if op & 0x0020:
                cnt = f"D{(op >> 9) & 7}"
            else:
                n = (op >> 9) & 7
                cnt = f"#{n if n else 8}"
            names = ["AS", "LS", "ROX", "RO"]
            return f"{names[kind]}{'L' if left else 'R'}.{size} {cnt},D{op & 7}", 2

        return f"dc.w ${op:04x}", 2

    def alu(self, op, pc, hi, mode, reg):
        bits = (op >> 6) & 7
        size = SIZES.get(bits & 3, "?")
        dn = (op >> 9) & 7
        if hi == 8:
            if bits == 3:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"DIVU {dst},D{dn}", 2 + n
            if bits == 7:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"DIVS {dst},D{dn}", 2 + n
            dst, n = self.ea(mode, reg, size, pc)
            return (f"OR.{size} D{dn},{dst}" if op & 0x0100 else f"OR.{size} {dst},D{dn}"), 2 + n
        if hi == 9:
            if bits == 3:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"SUBA.w {dst},A{dn}", 2 + n
            if bits == 7:
                dst, n = self.ea(mode, reg, "l", pc)
                return f"SUBA.l {dst},A{dn}", 2 + n
            dst, n = self.ea(mode, reg, size, pc)
            return (f"SUBX D{dn},{dst}" if mode <= 1 else f"SUB.{size} {dst},D{dn}"), 2 + n
        if hi == 0xB:
            if bits == 3:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"CMPA.w {dst},A{dn}", 2 + n
            if bits == 7:
                dst, n = self.ea(mode, reg, "l", pc)
                return f"CMPA.l {dst},A{dn}", 2 + n
            dst, n = self.ea(mode, reg, size, pc)
            if op & 0x0100:
                return (f"CMPM {dst}" if mode <= 1 else f"EOR.{size} D{dn},{dst}"), 2 + n
            return f"CMP.{size} {dst},D{dn}", 2 + n
        if hi == 0xC:
            if bits == 3:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"MULU {dst},D{dn}", 2 + n
            if bits == 7:
                dst, n = self.ea(mode, reg, "w", pc)
                return f"MULS {dst},D{dn}", 2 + n
            mask = op & 0xF1F8
            if mask == 0xC140:
                return f"EXG D{dn},D{op & 7}", 2
            if mask == 0xC148:
                return f"EXG A{dn},A{op & 7}", 2
            if mask == 0xC188:
                return f"EXG D{dn},A{op & 7}", 2
            dst, n = self.ea(mode, reg, size, pc)
            return (f"AND.{size} D{dn},{dst}" if op & 0x0100 else f"AND.{size} {dst},D{dn}"), 2 + n
        if bits == 3:
            dst, n = self.ea(mode, reg, "w", pc)
            return f"ADDA.w {dst},A{dn}", 2 + n
        if bits == 7:
            dst, n = self.ea(mode, reg, "l", pc)
            return f"ADDA.l {dst},A{dn}", 2 + n
        dst, n = self.ea(mode, reg, size, pc)
        return (f"ADDX D{dn},{dst}" if mode <= 1 else f"ADD.{size} {dst},D{dn}"), 2 + n


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    raw = open(sys.argv[1], "rb").read()
    swapped = bytearray(raw)
    for i in range(0, len(swapped) - 1, 2):
        swapped[i], swapped[i + 1] = swapped[i + 1], swapped[i]
    start = int(sys.argv[2], 0)
    count = int(sys.argv[3], 0) if len(sys.argv) > 3 else 0x40
    d = Dis(swapped)
    a = start
    end = start + count
    while a < end:
        text, n = d.one(a)
        print(f"{a:08x}: {text}")
        a += n
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
