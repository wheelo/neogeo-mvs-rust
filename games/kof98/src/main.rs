//! `kof98` — The King of Fighters '98 on the shared MVS board.
//!
//! The cartridge is a table row in `neogeo_mvs::roms::Game`; this binary only names it.

use std::process::ExitCode;

fn main() -> ExitCode {
    neogeo_mvs::cli::run(neogeo_mvs::roms::Game::Kof98)
}
