//! `kof97` — The King of Fighters '97 on the shared Rust board model.
//!
//! Same hardware, different cartridge: KOF '97 has a 128 KiB sound program, 12 MiB of ADPCM
//! samples and 40 MiB of sprite data (KOF '98 has 256 KiB / 16 MiB / 64 MiB), and its Arcade
//! Archives repack stores the ROMs **gzipped** (`p1.bin.gz` …). Everything below the cartridge —
//! the 68000, the LSPC, the YM2610, the 4K upscaler and its benchmarks — is the code from
//! the board, which is the point: one board model, two games.
//!
//!   kof97 verify  <roms>
//!   kof97 tiles   <roms> --out sheet.png [--filter lanczos3]
//!   kof97 compare <roms> --out compare.png
//!   kof97 bench   <roms> [--frames 120]
//!   kof97 selftest <roms> [--report DIR]

use std::process::ExitCode;

use neogeo_mvs::cli;
use neogeo_mvs::roms::Game;

fn main() -> ExitCode {
    cli::run(Game::Kof97)
}
