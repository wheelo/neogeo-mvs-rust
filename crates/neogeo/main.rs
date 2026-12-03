//! The `kof98-rust` command line: verify a ROM set, render tiles and 4K frames, benchmark the
//! upscaler, and run the audio + picture self-test. The implementation lives in
//! [`neogeo_mvs::cli`] so the KOF '97 counterpart shares all of it.

use std::process::ExitCode;

use neogeo_mvs::cli;
use neogeo_mvs::roms::Game;

fn main() -> ExitCode {
    cli::run(Game::Kof98)
}
