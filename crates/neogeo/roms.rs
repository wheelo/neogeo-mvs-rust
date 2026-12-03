//! ROM sets: finding them, checking them, and presenting them in the shape the board wants.
//!
//! Two layouts are understood:
//!
//! * [`Layout::Mame`] – the plain MAME `kof98` set: separate `242-p1.p1`, `242-p2.sp2`,
//!   `242-s1.s1`, `242-m1.m1`, `242-v1.v1` .. `242-v4.v4`, `242-c1.c1` .. `242-c8.c8`.
//! * [`Layout::Aca`] – the layout the Arcade Archives build ships: one file per part,
//!   with the banks concatenated (`p1.bin` = P1+P2, `v1.bin` = V1..V4, `c1.bin` = C1..C8).
//!
//! Nothing here trusts a file name: whatever is found is described (size + CRC-32) so it can be
//! compared with the MAME XML, and the assembled banks are what the rest of the project uses.
//! The project ships no game data and never will.

use std::fs;
use std::path::{Path, PathBuf};

use crate::util::crc32;

/// Where one part came from, for the report.
#[derive(Clone, Debug)]
pub struct PartInfo {
    pub role: &'static str,
    pub file: PathBuf,
    pub size: usize,
    pub crc: u32,
}

/// The cartridge as the board sees it: program, fix, sound program and the two sample/sprite ROMs.
pub struct RomSet {
    /// Program ROM, 5 MiB: 1 MiB fixed bank followed by 4 MiB banked window.
    pub program: Vec<u8>,
    /// The Z80's program ROM (256 KiB on this cart).
    pub sound_program: Vec<u8>,
    /// Fix-layer (text) tiles, 128 KiB.
    pub fix: Vec<u8>,
    /// ADPCM samples, 16 MiB.
    pub samples: Vec<u8>,
    /// Sprite graphics, 64 MiB.
    pub sprites: Vec<u8>,
    /// One line per file that was read.
    pub parts: Vec<PartInfo>,
    pub layout: Layout,
    /// Which cartridge the sizes above describe.
    pub game: Game,
    /// Size of the fixed program bank (`P1`), the base of the banked window.
    pub p1_size: usize,
    /// Whether this is KOF '98's protected cartridge: the P ROM arrives encrypted (a 2 MiB `P1`
    /// that `decrypt_kof98` turns into the 1 MiB fixed bank) and the board carries the ALTERA
    /// overlay that answers the header handshake. `false` for pre-decrypted sets and for KOF '97.
    pub protection: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Mame,
    Aca,
}

impl std::fmt::Display for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Layout::Mame => f.write_str("MAME set"),
            Layout::Aca => f.write_str("Arcade Archives repack"),
        }
    }
}

/// Which cartridge: the two Arcade Archives titles in this repository differ in three sizes, so
/// one loader serves both. KOF '98 has a 256 KiB sound program, 16 MiB of samples and 64 MiB of
/// sprites; KOF '97 has 128 KiB, 12 MiB and 40 MiB.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Game {
    Kof98,
    Kof97,
}

impl Game {
    /// Every cartridge this build knows. **Adding a game is a row here** plus a variant in `Game`;
    /// nothing else in the loader is game-specific.
    pub const ALL: [Game; 2] = [Game::Kof98, Game::Kof97];

    fn spec(self) -> &'static Spec {
        &CARTRIDGES[self as usize]
    }
    pub fn name(self) -> &'static str {
        self.spec().name
    }
    pub fn sizes(self) -> Sizes {
        self.spec().sizes
    }
    /// MAME file names for the program halves, in order.
    pub fn program_parts(self) -> [(&'static str, usize); 2] {
        self.spec().program
    }
    pub fn sound_part(self) -> &'static str {
        self.spec().sound
    }
    pub fn fix_part(self) -> &'static str {
        self.spec().fix
    }
    /// (file name, size) for each ADPCM bank.
    pub fn sample_parts(self) -> Vec<(&'static str, usize)> {
        self.spec().samples.to_vec()
    }
    pub fn sprite_parts(self) -> Vec<(&'static str, usize)> {
        self.spec().sprites.to_vec()
    }
}

/// One cartridge, as data. The loader reads only this; a new Arcade Archives title is a new row.
pub struct Spec {
    pub name: &'static str,
    pub sizes: Sizes,
    pub program: [(&'static str, usize); 2],
    pub sound: &'static str,
    pub fix: &'static str,
    pub samples: &'static [(&'static str, usize)],
    pub sprites: &'static [(&'static str, usize)],
}

const MIB4: usize = 4 * 1024 * 1024;
const MIB8: usize = 8 * 1024 * 1024;

/// Indexed by `Game as usize`, so keep the two lists in the same order.
pub const CARTRIDGES: &[Spec] = &[
    // KOF '98: 256 KiB sound program, 16 MiB samples, 64 MiB sprites, `242-*` names.
    Spec {
        name: "KOF '98",
        sizes: Sizes {
            program: 5 * 1024 * 1024,
            sound_program: 256 * 1024,
            fix: 128 * 1024,
            samples: 16 * 1024 * 1024,
            sprites: 64 * 1024 * 1024,
        },
        program: [("242-p1.p1", 1024 * 1024), ("242-p2.sp2", MIB4)],
        sound: "242-m1.m1",
        fix: "242-s1.s1",
        samples: &[
            ("242-v1.v1", MIB4),
            ("242-v2.v2", MIB4),
            ("242-v3.v3", MIB4),
            ("242-v4.v4", MIB4),
        ],
        sprites: &[
            ("242-c1.c1", MIB8),
            ("242-c2.c2", MIB8),
            ("242-c3.c3", MIB8),
            ("242-c4.c4", MIB8),
            ("242-c5.c5", MIB8),
            ("242-c6.c6", MIB8),
            ("242-c7.c7", MIB8),
            ("242-c8.c8", MIB8),
        ],
    },
    // KOF '97: 128 KiB sound program, 12 MiB samples, 40 MiB sprites, `232-*` names, and its last
    // two sprite banks are half-sized in the reference set.
    Spec {
        name: "KOF '97",
        sizes: Sizes {
            program: 5 * 1024 * 1024,
            sound_program: 128 * 1024,
            fix: 128 * 1024,
            samples: 12 * 1024 * 1024,
            sprites: 40 * 1024 * 1024,
        },
        program: [("232-p1.p1", 1024 * 1024), ("232-p2.sp2", MIB4)],
        sound: "232-m1.m1",
        fix: "232-s1.s1",
        samples: &[("232-v1.v1", MIB4), ("232-v2.v2", MIB4), ("232-v3.v3", MIB4)],
        sprites: &[
            ("232-c1.c1", MIB8),
            ("232-c2.c2", MIB8),
            ("232-c3.c3", MIB8),
            ("232-c4.c4", MIB8),
            ("232-c5.c5", MIB4),
            ("232-c6.c6", MIB4),
        ],
    },
];

/// The program ROM is `P1` (fixed) followed by `P2` (banked): a `P2`-relative address becomes a
/// file offset by adding `P1`'s size. It is 1 MiB on KOF '97 and 2 MiB on the KOF '98 set this
/// project was tested with, so the size travels with the loaded set.
pub const P1_SIZE: usize = 0x100000;

/// The MVS P ROM and the system ROM are stored **byte-swapped**: every 16-bit word has its two
/// bytes the other way round, so `NEO-GEO` reads as `EN-OEG` and the reset vector reads as
/// `$C0000204` instead of `$00C00402`. Swap on load so everything downstream sees real 68000 words.
pub fn swap_words(data: &mut [u8]) {
    let mut i = 0;
    while i + 1 < data.len() {
        data.swap(i, i + 1);
        i += 2;
    }
}

/// KOF '98's program ROM is encrypted with an early scheme unlike the later Neo Geo sets, and the
/// cartridge runs only after this permutation. Faithful port of
/// `kof98_prot_device::decrypt_68k` (`src/devices/bus/neogeo/prot_kof98.cpp`), which MAME applies
/// to the byte-swapped 6 MiB image — `P1` (2 MiB, the encrypted 16 Mbit mask ROM) followed by `P2`
/// (4 MiB) — and leaves the board's real program: a 1 MiB fixed bank plus a 4 MiB banked window.
///
/// Only whole 16-bit words move, so each word's byte order is preserved: call this **after**
/// [`swap_words`], exactly as MAME does (`ROM_LOAD16_WORD_SWAP` then `decrypt_all`).
pub fn decrypt_kof98(program: &mut Vec<u8>) {
    assert!(
        program.len() >= 0x600000,
        "KOF '98's encrypted image is P1 (2 MiB) + P2 (4 MiB), {} bytes given",
        program.len()
    );
    const SEC: [usize; 8] = [
        0x000000, 0x100000, 0x000004, 0x100004, 0x10000a, 0x00000a, 0x10000e, 0x00000e,
    ];
    const POS: [usize; 4] = [0x000, 0x004, 0x00a, 0x00e];
    let dst = program[..0x200000].to_vec();
    let mut i = 0x800usize;
    while i < 0x100000 {
        for j in (0..0x100).step_by(0x10) {
            for k in (0..16).step_by(2) {
                let s = i + j + SEC[k / 2];
                let a = i + j + k;
                program[a..a + 2].copy_from_slice(&dst[s + 0x100..s + 0x102]);
                program[a + 0x100..a + 0x102].copy_from_slice(&dst[s..s + 2]);
            }
            // Three 64 KiB bands take a different path through the last four words of each block.
            if (0x080000..0x0c0000).contains(&i) {
                for &p in &POS {
                    let a = i + j + p;
                    program[a..a + 2].copy_from_slice(&dst[a..a + 2]);
                    program[a + 0x100..a + 0x102].copy_from_slice(&dst[a + 0x100..a + 0x102]);
                }
            } else if i >= 0x0c0000 {
                for &p in &POS {
                    let a = i + j + p;
                    program[a..a + 2].copy_from_slice(&dst[a + 0x100..a + 0x102]);
                    program[a + 0x100..a + 0x102].copy_from_slice(&dst[a..a + 2]);
                }
            }
        }
        program[i..i + 2].copy_from_slice(&dst[i..i + 2]);
        program[i + 2..i + 4].copy_from_slice(&dst[i + 0x100000..i + 0x100002]);
        program[i + 0x100..i + 0x102].copy_from_slice(&dst[i + 0x100..i + 0x102]);
        program[i + 0x102..i + 0x104].copy_from_slice(&dst[i + 0x100100..i + 0x100102]);
        i += 0x200;
    }
    // `memmove(&src[0x100000], &src[0x200000], 0x400000)`: the decrypted fixed bank overwrites P1's
    // second MiB, and P2 slides down to become the banked window.
    program.copy_within(0x200000..0x600000, 0x100000);
    program.truncate(0x500000);
}

#[derive(Clone, Copy, Debug)]
pub struct Sizes {
    pub program: usize,
    pub sound_program: usize,
    pub fix: usize,
    pub samples: usize,
    pub sprites: usize,
}

/// KOF '98's sizes, kept as constants because most of the code and the docs talk about that cart.
pub const PROGRAM_SIZE: usize = 5 * 1024 * 1024;
pub const SOUND_PROGRAM_SIZE: usize = 256 * 1024;
pub const FIX_SIZE: usize = 128 * 1024;
pub const SAMPLES_SIZE: usize = 16 * 1024 * 1024;
pub const SPRITES_SIZE: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct LoadError(pub String);

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoadError {}

fn err<T>(msg: impl Into<String>) -> Result<T, LoadError> {
    Err(LoadError(msg.into()))
}

impl RomSet {
    /// Read a KOF '98 set (either layout).
    pub fn load(dir: &Path) -> Result<Self, LoadError> {
        Self::load_game(dir, Game::Kof98)
    }

    /// Read a set for the given cartridge.
    pub fn load_game(dir: &Path, game: Game) -> Result<Self, LoadError> {
        let entries = fs::read_dir(dir)
            .map_err(|e| LoadError(format!("cannot read {}: {e}", dir.display())))?;
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            files.push((name, p));
        }
        if files.is_empty() {
            return err(format!("{} holds no ROM files", dir.display()));
        }

        // Which layout? The repack's `p1.bin` is 5 MiB on its own; the MAME set's `242-p1.p1`
        // is 1 MiB. Name and size together settle it without guessing.
        // A repack is recognised by the name alone; a wrong size is then reported as such instead
        // of falling through to the MAME names and claiming a file is missing.
        let repack = files.iter().find(|(n, _)| n == "p1.bin");
        if let Some((_, path)) = repack {
            let got = file_len(path);
            let want = game.sizes().program;
            if got != want {
                return err(format!(
                    "{} is {got} bytes, but {}'s program bank is {want} bytes",
                    path.display(),
                    game.name()
                ));
            }
            let mut set = Self::load_aca(&files, game)?;
            swap_words(&mut set.program);
            return Ok(set);
        }
        let mut set = Self::load_mame(&files, game)?;
        swap_words(&mut set.program);
        if set.protection {
            decrypt_kof98(&mut set.program);
            set.p1_size = P1_SIZE;
        }
        Ok(set)
    }

    fn load_aca(files: &[(String, PathBuf)], game: Game) -> Result<Self, LoadError> {
        let sizes = game.sizes();
        let want = |name: &str| {
            files
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, p)| p.clone())
        };
        let mut parts = Vec::new();
        let read = |name: &str, role: &'static str, expect: usize, parts: &mut Vec<PartInfo>| {
            let path = want(name).ok_or_else(|| LoadError(format!("missing {name}")))?;
            let data = read_part(&path, role, expect, parts)?;
            Ok::<Vec<u8>, LoadError>(data)
        };
        let program = read("p1.bin", "program (P1+P2)", sizes.program, &mut parts)?;
        let sound_program = read(
            "m1.bin",
            "sound program (M1)",
            sizes.sound_program,
            &mut parts,
        )?;
        let fix = read("s1.bin", "fix tiles (S1)", sizes.fix, &mut parts)?;
        let samples = read("v1.bin", "ADPCM samples", sizes.samples, &mut parts)?;
        let sprites = read("c1.bin", "sprites", sizes.sprites, &mut parts)?;
        let p1_size = P1_SIZE; // the repack always splits at 1 MiB
                               // The repack is the already-decrypted image (its program is the board's 5 MiB directly),
                               // so it needs no `decrypt_kof98`.
        Ok(Self {
            program,
            sound_program,
            fix,
            samples,
            sprites,
            parts,
            layout: Layout::Aca,
            game,
            p1_size,
            protection: false,
        })
    }

    fn load_mame(files: &[(String, PathBuf)], game: Game) -> Result<Self, LoadError> {
        let sizes = game.sizes();
        let mut parts = Vec::new();
        let mut program = Vec::with_capacity(sizes.program);
        let (p1_name, p1_expect) = game.program_parts()[0];
        let (p2_name, p2_expect) = game.program_parts()[1];
        // The fixed bank is 1 MiB in the reference sets and 2 MiB in some KOF '98 dumps; take the
        // file's real size (bounded) so both load, and carry it as the bank base.
        let p1_path = find(files, p1_name)?;
        let p1_len = file_len(&p1_path);
        if p1_len != p1_expect && p1_len != 2 * 1024 * 1024 {
            return err(format!(
                "{} is {p1_len} bytes; the fixed program bank must be {} or {} bytes",
                p1_path.display(),
                p1_expect,
                2 * 1024 * 1024
            ));
        }
        program.extend_from_slice(&read_part(
            &p1_path,
            "program (P1, fixed bank)",
            p1_len,
            &mut parts,
        )?);
        let p2_path = find(files, p2_name)?;
        program.extend_from_slice(&read_part(
            &p2_path,
            "program (P2, banked)",
            p2_expect,
            &mut parts,
        )?);
        // A 2 MiB P1 is the encrypted 16 Mbit mask ROM; a 1 MiB one (`242-pn1.p1` on kof98h, and
        // every KOF '97 set) is already plain. Only the encrypted cart carries the protection latch.
        let protection = game == Game::Kof98 && p1_len == 2 * 1024 * 1024;
        let p1_size = p1_len;
        let sound_program = read_part(
            &find(files, game.sound_part())?,
            "sound program (M1)",
            sizes.sound_program,
            &mut parts,
        )?;
        let fix = read_part(
            &find(files, game.fix_part())?,
            "fix tiles (S1)",
            sizes.fix,
            &mut parts,
        )?;

        let mut samples = Vec::with_capacity(sizes.samples);
        for (name, expect) in game.sample_parts() {
            let path = find(files, name)?;
            samples.extend_from_slice(&read_part(&path, "ADPCM samples", expect, &mut parts)?);
        }
        let mut sprites = Vec::with_capacity(sizes.sprites);
        for (name, expect) in game.sprite_parts() {
            let path = find(files, name)?;
            sprites.extend_from_slice(&read_part(&path, "sprites", expect, &mut parts)?);
        }
        Ok(Self {
            program,
            sound_program,
            fix,
            samples,
            sprites,
            parts,
            layout: Layout::Mame,
            game,
            p1_size,
            protection,
        })
    }

    /// A human-readable report of what was loaded (printed by `--verify`).
    pub fn report(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "cartridge: {}\nlayout: {}\n",
            self.game.name(),
            self.layout
        ));
        for p in &self.parts {
            s.push_str(&format!(
                "  {:<24} {:>10} bytes  crc32 {:08x}  {}\n",
                p.role,
                p.size,
                p.crc,
                p.file.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        s.push_str(&format!(
            "  banks: program {} MiB, sound program {} KiB, fix {} KiB, samples {} MiB, sprites {} MiB\n",
            self.program.len() / (1024 * 1024),
            self.sound_program.len() / 1024,
            self.fix.len() / 1024,
            self.samples.len() / (1024 * 1024),
            self.sprites.len() / (1024 * 1024)
        ));
        s
    }
}

/// The MVS system ROM, supplied by the user. This project ships none.
///
/// A directory (an extracted `neogeo.zip`) is searched for the usual images; a single file is used
/// as-is. The BIOS is 128 KiB on every MVS revision this model knows; `sfix` (the BIOS text ROM)
/// is optional and only changes which font the FIX layer falls back to.
pub struct Bios {
    pub program: Vec<u8>,
    pub fix: Vec<u8>,
    /// The **BIOS sound program** (`sm1.sm1`). The Z80 runs it at power-on; the cartridge's own
    /// `M1` only takes over once the boot code switches banks. Starting the Z80 on the cartridge's
    /// program leaves the BIOS polling for a reply that never comes.
    pub sound: Vec<u8>,
    /// `000-lo.lo`, the **sprite vertical-zoom table** (the sprite unit looks up
    /// `(zoom_y << 8) | line` in its first 64 KiB). Optional: without it the renderer assumes
    /// "no zoom", which is exactly that table's `zoom_y = 0xFF` row.
    pub l0: Vec<u8>,
    pub source: PathBuf,
}

/// Names the MVS BIOS images are distributed under, most common first.
const BIOS_NAMES: [&str; 12] = [
    "sp-s2.sp1",
    "sp-s.sp1",
    "sp-e.sp1",
    "sp-j2.sp1",
    "sp-1v1_3db8c.bin",
    "sp-u2.sp1",
    "vs-bios.rom",
    "uni-bios_2_3.rom",
    "sp1.jipan.1024",
    "bios.bin",
    "neogeo.bin",
    "sp-45.sp1",
];
/// The BIOS text (fix) ROM. `000-lo.lo` is the zoom table and `sm1.sm1` is the sound program, so
/// neither belongs here.
const BIOS_FIX_NAMES: [&str; 3] = ["sfix.sfix", "sfix.sfx", "sfix.bin"];
/// The BIOS's own Z80 program.
const BIOS_SOUND_NAMES: [&str; 2] = ["sm1.sm1", "sm1.sfx"];

/// `000-lo.lo`: the sprite vertical-zoom lookup table (the L0 ROM).
const BIOS_LO_NAMES: [&str; 3] = ["000-lo.lo", "000-lo.lo.bin", "lo.lo"];

impl Bios {
    pub fn load(path: &Path) -> Result<Self, LoadError> {
        if path.is_file() {
            let program = fs::read(path)
                .map_err(|e| LoadError(format!("cannot read {}: {e}", path.display())))?;
            let mut program = program;
            swap_words(&mut program);
            if program.len() < 0x10000 {
                return err(format!(
                    "{} is {} bytes, too small to be an MVS system ROM (expected 128 KiB)",
                    path.display(),
                    program.len()
                ));
            }
            return Ok(Self {
                program,
                fix: Vec::new(),
                sound: Vec::new(),
                l0: Vec::new(),
                source: path.to_path_buf(),
            });
        }
        let entries = fs::read_dir(path)
            .map_err(|e| LoadError(format!("cannot read {}: {e}", path.display())))?;
        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                files.push((
                    p.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_ascii_lowercase(),
                    p,
                ));
            }
        }
        let find = |names: &[&str]| -> Option<PathBuf> {
            names.iter().find_map(|want| {
                files
                    .iter()
                    .find(|(n, _)| n == want)
                    .map(|(_, p)| p.clone())
            })
        };
        let Some(program_path) = find(&BIOS_NAMES) else {
            return err(format!(
                "no MVS system ROM in {} (looked for {})",
                path.display(),
                BIOS_NAMES.join(", ")
            ));
        };
        let mut program = fs::read(&program_path)
            .map_err(|e| LoadError(format!("cannot read {}: {e}", program_path.display())))?;
        // The system ROM is byte-swapped in every set, exactly like the P ROM.
        swap_words(&mut program);
        let fix = find(&BIOS_FIX_NAMES)
            .and_then(|p| fs::read(p).ok())
            .unwrap_or_default();
        let sound = find(&BIOS_SOUND_NAMES)
            .and_then(|p| fs::read(p).ok())
            .unwrap_or_default();
        // `000-lo.lo` is *not* byte-swapped: it is a byte table, not 68k code.
        let l0 = find(&BIOS_LO_NAMES)
            .and_then(|p| fs::read(p).ok())
            .unwrap_or_default();
        Ok(Self {
            program,
            fix,
            sound,
            l0,
            source: program_path,
        })
    }
}

fn file_len(p: &Path) -> usize {
    fs::metadata(p).map(|m| m.len() as usize).unwrap_or(0)
}

/// Find a part by its core name, ignoring the extension MAME uses: sets in the wild name the same
/// file `242-p1.p1`, `242-p1.bin` or `242-p1.sp2`, and every one of them is the same ROM.
fn find(files: &[(String, PathBuf)], name: &str) -> Result<PathBuf, LoadError> {
    let stem = name.split('.').next().unwrap_or(name);
    files
        .iter()
        .find(|(n, _)| n == name || n.split('.').next() == Some(stem))
        .map(|(_, p)| p.clone())
        .ok_or_else(|| LoadError(format!("missing {name} (is this really a Neo Geo set?)")))
}

fn read_part(
    path: &Path,
    role: &'static str,
    expect: usize,
    parts: &mut Vec<PartInfo>,
) -> Result<Vec<u8>, LoadError> {
    let data =
        fs::read(path).map_err(|e| LoadError(format!("cannot read {}: {e}", path.display())))?;
    if data.len() != expect {
        return err(format!(
            "{} is {} bytes, expected {expect} for {role}",
            path.display(),
            data.len()
        ));
    }
    parts.push(PartInfo {
        role,
        file: path.to_path_buf(),
        size: data.len(),
        crc: crc32(&data),
    });
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kof98_decryption_permutes_words_like_mame() {
        // A position-dependent pattern makes every byte distinguishable. MAME's first copy
        // (`memcpy(&src[i+j+k], &dst[i+j+sec[k/2]+0x100], 2)` with i=$800, j=$10, k=0, sec[0]=0)
        // swaps the words at $810 and $910; the per-block tail does not touch those two.
        let mut program: Vec<u8> = (0..0x600000u32).map(|n| (n ^ (n >> 8)) as u8).collect();
        let before = program.clone();
        decrypt_kof98(&mut program);
        assert_eq!(
            program.len(),
            0x500000,
            "the board's 1 MiB fixed + 4 MiB banked program"
        );
        assert_eq!(&program[0x810..0x812], &before[0x910..0x912]);
        assert_eq!(&program[0x910..0x912], &before[0x810..0x812]);
    }

    #[test]
    fn sizes_match_the_board() {
        // The program is 1 MiB fixed + 4 MiB banked, the sample ROM is four 4 MiB banks, the
        // sprite ROM is eight 8 MiB banks: the numbers the ACA repack is built from.
        assert_eq!(PROGRAM_SIZE, 1024 * 1024 + 4 * 1024 * 1024);
        assert_eq!(SAMPLES_SIZE, 4 * 4 * 1024 * 1024);
        assert_eq!(SPRITES_SIZE, 8 * 8 * 1024 * 1024);
    }
}
