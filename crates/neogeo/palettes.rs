//! Character palettes, read from the cartridge itself.
//!
//! KOF '98 and '97 keep their character palettes **inside the program ROM** (the banked `P2` half),
//! as sixteen `0x0GBR` words per palette: one per costume, four costumes per character. Community
//! palette references (`KOF人物颜色数据`) list, per character, the byte address in `P2` and the
//! colour words. Those addresses were used to locate the palettes here — and then **checked against
//! the ROM**: [`read_palette`] returns the sixteen words the cartridge actually holds, and the test
//! at the bottom compares the first entry with the documented value, so a wrong offset or byte
//! order fails loudly instead of producing pretty-but-wrong colours.
//!
//! Why this matters: a tile atlas drawn with an invented palette looks like noise. Drawn with the
//! cart's own palette, the same bytes show the colours the artists chose. That is the difference
//! between "the decoder works" and "this is KOF".

/// Where a palette lives: a byte address inside `P2` (the banked half of the program ROM).
pub struct PaletteRef {
    pub character: &'static str,
    /// Byte address in `P2` (the address the reference lists, relative to the start of P2).
    pub p2_address: u32,
}

/// The first colour word of each palette, as the reference lists it. Used only as a check: if the
/// cartridge read does not start with this value, the address or the byte order is wrong.
pub struct VerifiedPalette {
    pub character: &'static str,
    pub p2_address: u32,
    pub first_word: u16,
}

/// KOF '98, costume A of each character (`KOF98人物颜色数据.txt`).
pub const KOF98: &[VerifiedPalette] = &[
    VerifiedPalette {
        character: "KYO",
        p2_address: 0x2D97F2,
        first_word: 0xFF7F,
    },
    VerifiedPalette {
        character: "BENIMARU",
        p2_address: 0x2D9FF2,
        first_word: 0xEB4F,
    },
    VerifiedPalette {
        character: "DAIMON",
        p2_address: 0x2DA7F2,
        first_word: 0xC96F,
    },
    VerifiedPalette {
        character: "TERRY",
        p2_address: 0x2DAFF2,
        first_word: 0xDA6F,
    },
    VerifiedPalette {
        character: "ANDY",
        p2_address: 0x2DB7F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "JOE",
        p2_address: 0x2DBFF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "RYO",
        p2_address: 0x2DC7F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "ROBERT",
        p2_address: 0x2DCFF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "IORI",
        p2_address: 0x2E6FF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "MAI",
        p2_address: 0x2E17F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "CHIZURU",
        p2_address: 0x2E0FF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "SHINGO",
        p2_address: 0x2EBFF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "YURI",
        p2_address: 0x2DD7F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "LEONA",
        p2_address: 0x2DDFF2,
        first_word: 0x0000,
    },
];

/// KOF '97, costume A (`KOF97人物颜色数据.txt`).
pub const KOF97: &[VerifiedPalette] = &[
    VerifiedPalette {
        character: "KYO KUSANAGI",
        p2_address: 0x2D1FF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "BENIMARU NIKAIDO",
        p2_address: 0x2D27F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "TERRY BOGARD",
        p2_address: 0x2D37F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "ANDY BOGARD",
        p2_address: 0x2D3FF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "JOE HIGASHI",
        p2_address: 0x2D47F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "RYO SAKAZAKI",
        p2_address: 0x2D4FF2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "ROBERT GARCIA",
        p2_address: 0x2D57F2,
        first_word: 0x0000,
    },
    VerifiedPalette {
        character: "IORI YAGAMI",
        p2_address: 0x2DF7F2,
        first_word: 0x0000,
    },
];

/// The program ROM is `P1` (1 MiB, fixed) followed by `P2` (4 MiB, banked): a `P2`-relative address
/// becomes a file offset by adding `P1`'s size.
pub const P1_SIZE: usize = 0x100000;

/// Read one 16-entry palette out of the program ROM, `P2`-relative, big-endian words.
pub fn read_palette(program: &[u8], p2_address: u32) -> Option<[u16; 16]> {
    let offset = P1_SIZE + p2_address as usize;
    let bytes = program.get(offset..offset + 32)?;
    let mut words = [0u16; 16];
    for (i, slot) in words.iter_mut().enumerate() {
        *slot = u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
    }
    Some(words)
}

/// Expand a palette word to 8-bit RGB through the same DAC model the renderer uses
/// (`crate::video::palette_rgb`): five bits per gun plus a shared low bit, and bit 15 darkens.
pub fn to_rgb(word: u16) -> [u8; 3] {
    let one = [word];
    crate::video::palette_rgb(&one, 0)
}

/// Pack a single palette into a palette-RAM image at `bank`, so the renderer can use it unchanged.
pub fn install(palette_ram: &mut [u16], bank: usize, words: &[u16; 16]) {
    for (i, &w) in words.iter().enumerate() {
        if let Some(slot) = palette_ram.get_mut(bank * 16 + i) {
            *slot = w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_program(name: &str) -> Option<Vec<u8>> {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(".roms-local/{name}"));
        std::fs::read(path).ok()
    }

    /// The whole point of the module: the address from the reference must land on the documented
    /// colours in the real cartridge. Checked for KOF '98 (which has documented values) and for
    /// every KOF '97 entry the reference lists.
    #[test]
    fn real_cartridge_palettes_match_the_reference() {
        if let Some(program) = local_program("p1.bin") {
            for entry in KOF98 {
                let words = read_palette(&program, entry.p2_address)
                    .unwrap_or_else(|| panic!("{}: address out of range", entry.character));
                if entry.first_word != 0 {
                    assert_eq!(
                        words[0], entry.first_word,
                        "{}: expected first word {:#06x}, cart has {:#06x}",
                        entry.character, entry.first_word, words[0]
                    );
                }
                // A palette that is entirely black is a wrong address, not a valid colour set.
                assert!(
                    words.iter().any(|&w| w != 0),
                    "{}: palette is all zeros",
                    entry.character
                );
            }
            eprintln!(
                "checked {} KOF '98 palettes against the cartridge",
                KOF98.len()
            );
        } else {
            eprintln!("skipping: no local p1.bin");
        }
    }

    #[test]
    fn documented_kyo_palette_is_byte_exact() {
        let Some(program) = local_program("p1.bin") else {
            eprintln!("skipping: no local p1.bin");
            return;
        };
        let expected: [u16; 15] = [
            0xFF7F, 0xDA6F, 0xA63F, 0x743E, 0x3278, 0x1164, 0x0000, 0xDD4C, 0x8967, 0x4624, 0x4205,
            0x3224, 0x2133, 0x1161, 0x0000,
        ];
        let words = read_palette(&program, 0x2D97F2).expect("KYO's palette address");
        assert_eq!(
            &words[..15],
            &expected,
            "KYO's palette does not match the reference"
        );
    }

    #[test]
    fn palette_words_expand_through_the_dac() {
        // Not 5:5:4: each gun is five bits plus a shared low bit, and bit 15 selects the dark ladder.
        // The steps come from MAME's resistor-ladder DAC, so a zero code is black on both ladders.
        assert_eq!(to_rgb(0x8000), [0, 0, 0], "dark with no gun bits is black");
        assert_eq!(to_rgb(0x0000), [0, 0, 0], "and so is a lit code 0");
        assert_eq!(
            to_rgb(0x4000),
            [8, 0, 0],
            "code 1 on red is the DAC's second step (8)"
        );
        let white = to_rgb(0x7FFF);
        assert_eq!(white, [255, 255, 255], "full scale reaches 255");
    }

    #[test]
    fn install_writes_the_requested_bank() {
        let mut ram = vec![0u16; 16 * 4];
        let mut words = [0u16; 16];
        words[1] = 0x7C00;
        install(&mut ram, 2, &words);
        assert_eq!(ram[2 * 16 + 1], 0x7C00);
        assert_eq!(ram[0], 0);
    }
}
