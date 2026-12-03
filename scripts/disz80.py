#!/usr/bin/env python3
"""A small Z80 disassembler, for reading the MVS sound driver.

Analysis only. Same purpose as scripts/dis68k.py: "the Z80 is spinning at 0x304D" can only be read
out of the code.

    python3 scripts/disz80.py <sm1-file> <hex-start> [byte-count]

Z80 ROMs are plain bytes (no byte-swapping), so this reads the file directly.
"""
import sys

R = ["B", "C", "D", "E", "H", "L", "(HL)", "A"]
RP = ["BC", "DE", "HL", "SP"]
RP2 = ["BC", "DE", "HL", "AF"]
CC = ["NZ", "Z", "NC", "C", "PO", "PE", "P", "M"]
ALU = ["ADD A,", "ADC A,", "SUB ", "SBC A,", "AND ", "XOR ", "OR ", "CP "]
ROT = ["RLC", "RRC", "RL", "RR", "SLA", "SRA", "SLL", "SRL"]


class Dis:
    def __init__(self, d, base):
        self.d = d
        self.base = base

    def b(self, a):
        i = a - self.base
        return self.d[i] if 0 <= i < len(self.d) else 0

    def one(self, a):
        op = self.b(a)
        n = 1
        rel = lambda: (a + 2 + (self.b(a + 1) if self.b(a + 1) < 0x80 else self.b(a + 1) - 0x100)) & 0xFFFF
        imm16 = lambda: self.b(a + 1) | (self.b(a + 2) << 8)

        if op == 0xCB:
            sub = self.b(a + 1)
            x, y, z = sub >> 6, (sub >> 3) & 7, sub & 7
            if x == 0:
                return f"{ROT[y]} {R[z]}", 2
            if x == 1:
                return f"BIT {y},{R[z]}", 2
            if x == 2:
                return f"RES {y},{R[z]}", 2
            return f"SET {y},{R[z]}", 2

        if op == 0xED:
            sub = self.b(a + 1)
            if sub == 0xB0:
                return "LDIR", 2
            if sub == 0xB8:
                return "LDDR", 2
            if sub == 0x40 or (sub & 0xC7) == 0x40:
                return f"IN {R[(sub >> 3) & 7]},(C)", 2
            if (sub & 0xC7) == 0x41:
                return f"OUT (C),{R[(sub >> 3) & 7]}", 2
            if sub in (0x44, 0x4C, 0x54, 0x5C, 0x64, 0x6C, 0x74, 0x7C):
                return "NEG", 2
            if sub in (0x45, 0x4D, 0x55, 0x5D, 0x65, 0x6D, 0x75, 0x7D):
                return "RETN" if sub != 0x4D else "RETI", 2
            if sub == 0x56:
                return "IM 1", 2
            if sub == 0x5E:
                return "IM 2", 2
            if sub == 0x46:
                return "IM 0", 2
            if sub in (0x57,):
                return "LD A,I", 2
            if sub in (0x5F,):
                return "LD A,R", 2
            if sub in (0x47,):
                return "LD I,A", 2
            if (sub & 0xCF) == 0x43:
                return f"LD (${imm16():04x}),{RP[(sub >> 4) & 3]}", 4
            if (sub & 0xCF) == 0x4B:
                return f"LD {RP[(sub >> 4) & 3]},(${imm16():04x})", 4
            return f"ED {sub:02x}", 2

        if op == 0xDD or op == 0xFD:
            ix = "IX" if op == 0xDD else "IY"
            sub = self.b(a + 1)
            if sub == 0x21:
                return f"LD {ix},${imm16():04x}", 4
            if sub == 0x22:
                return f"LD (${imm16():04x}),{ix}", 4
            if sub == 0x2A:
                return f"LD {ix},(${imm16():04x})", 4
            if sub == 0x36:
                d = self.b(a + 2)
                return f"LD ({ix}{d:+d}),${self.b(a + 3):02x}", 4
            if sub in (0x23,):
                return f"INC {ix}", 2
            if sub in (0x2B,):
                return f"DEC {ix}", 2
            if sub in (0xE5,):
                return f"PUSH {ix}", 2
            if sub in (0xE1,):
                return f"POP {ix}", 2
            if sub in (0xE9,):
                return f"JP ({ix})", 2
            return f"{op:02x} {sub:02x}", 2

        # 0x00-0x3F
        if op == 0x00:
            return "NOP", 1
        if op == 0x76:
            return "HALT", 1
        if op == 0xF3:
            return "DI", 1
        if op == 0xFB:
            return "EI", 1
        if op == 0x08:
            return "EX AF,AF'", 1
        if op == 0xD9:
            return "EXX", 1
        if op == 0x07:
            return "RLCA", 1
        if op == 0x0F:
            return "RRCA", 1
        if op == 0x17:
            return "RLA", 1
        if op == 0x1F:
            return "RRA", 1
        if op == 0x27:
            return "DAA", 1
        if op == 0x2F:
            return "CPL", 1
        if op == 0x37:
            return "SCF", 1
        if op == 0x3F:
            return "CCF", 1
        if op == 0x18:
            return f"JR ${rel():04x}", 2
        if (op & 0xE7) == 0x20:
            return f"JR {CC[(op >> 3) & 3]},${rel():04x}", 2
        if op == 0x10:
            return f"DJNZ ${rel():04x}", 2
        # The 3-byte absolute loads/stores. Missing these shifted every following line, which is
        # what made the region around $0136 read as data.
        if op == 0x32:
            return f"LD (${imm16():04x}),A", 3
        if op == 0x3A:
            return f"LD A,(${imm16():04x})", 3
        if op == 0x22:
            return f"LD (${imm16():04x}),HL", 3
        if op == 0x2A:
            return f"LD HL,(${imm16():04x})", 3
        if op == 0xED or op == 0xCB:
            pass
        if (op & 0xCF) == 0x01:
            return f"LD {RP[(op >> 4) & 3]},${imm16():04x}", 3
        if (op & 0xCF) == 0x03:
            return f"INC {RP[(op >> 4) & 3]}", 1
        if (op & 0xCF) == 0x0B:
            return f"DEC {RP[(op >> 4) & 3]}", 1
        if (op & 0xCF) == 0x09:
            return f"ADD HL,{RP[(op >> 4) & 3]}", 1
        if (op & 0xC7) == 0x06:
            return f"LD {R[(op >> 3) & 7]},${self.b(a + 1):02x}", 2
        if (op & 0xC7) == 0x04:
            return f"INC {R[(op >> 3) & 7]}", 1
        if (op & 0xC7) == 0x05:
            return f"DEC {R[(op >> 3) & 7]}", 1
        if (op & 0xC7) == 0xC6:
            return f"{ALU[(op >> 3) & 7]}${self.b(a + 1):02x}", 2
        if (op & 0xCF) == 0xC1:
            return f"POP {RP2[(op >> 4) & 3]}", 1
        if (op & 0xCF) == 0xC5:
            return f"PUSH {RP2[(op >> 4) & 3]}", 1
        if op in (0xC9,):
            return "RET", 1
        if op in (0xC3,):
            return f"JP ${imm16():04x}", 3
        if op in (0xCD,):
            return f"CALL ${imm16():04x}", 3
        if op in (0xD3,):
            return f"OUT (${self.b(a + 1):02x}),A", 2
        if op in (0xDB,):
            return f"IN A,(${self.b(a + 1):02x})", 2
        if op in (0xE9,):
            return "JP (HL)", 1
        if op in (0xF9,):
            return "LD SP,HL", 1
        if (op & 0xC7) == 0xC0:
            return f"RET {CC[(op >> 3) & 7]}", 1
        if (op & 0xC7) == 0xC2:
            return f"JP {CC[(op >> 3) & 7]},${imm16():04x}", 3
        if (op & 0xC7) == 0xC4:
            return f"CALL {CC[(op >> 3) & 7]},${imm16():04x}", 3
        if (op & 0xC7) == 0xC7:
            return f"RST {op & 0x38:02x}", 1
        if (op & 0xC0) == 0x40:
            return f"LD {R[(op >> 3) & 7]},{R[op & 7]}", 1
        if (op & 0xC0) == 0x80:
            return f"{ALU[(op >> 3) & 7]}{R[op & 7]}", 1
        return f"db {op:02x}", 1


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    data = open(sys.argv[1], "rb").read()
    start = int(sys.argv[2], 0)
    count = int(sys.argv[3], 0) if len(sys.argv) > 3 else 0x40
    d = Dis(data, 0)
    a = start
    end = start + count
    while a < end:
        text, n = d.one(a)
        print(f"{a:04x}: {text}")
        a += n
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
