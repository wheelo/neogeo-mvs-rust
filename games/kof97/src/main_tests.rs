//! The cartridge this crate drives: KOF '97's sizes and file names must stay distinct from
//! KOF '98's, because they share one board model and a mix-up would load the wrong ROM set.

use neogeo_mvs::roms::{Game, RomSet};

#[test]
fn kof97_describes_its_own_cartridge() {
    let s = Game::Kof97.sizes();
    assert_eq!(s.program, 5 * 1024 * 1024, "P1+P2");
    assert_eq!(s.sound_program, 128 * 1024, "KOF '97's M1 is half of KOF '98's");
    assert_eq!(s.fix, 128 * 1024);
    assert_eq!(s.samples, 12 * 1024 * 1024, "V1..V3");
    assert_eq!(s.sprites, 40 * 1024 * 1024, "C1..C5");
}

#[test]
fn kof97_and_kof98_do_not_share_a_rom_set() {
    let a = Game::Kof97.sizes();
    let b = Game::Kof98.sizes();
    assert_ne!(a.sound_program, b.sound_program);
    assert_ne!(a.samples, b.samples);
    assert_ne!(a.sprites, b.sprites);
    assert_eq!(Game::Kof97.program_parts()[0].0, "232-p1.p1");
    assert_eq!(Game::Kof98.program_parts()[0].0, "242-p1.p1");
    assert_eq!(Game::Kof97.sample_parts().len(), 3);
    assert_eq!(Game::Kof98.sample_parts().len(), 4);
    assert_eq!(Game::Kof97.sprite_parts().len(), 6, "C1..C6, the last two half-sized");
    assert_eq!(Game::Kof98.sprite_parts().len(), 8);
}

#[test]
fn a_kof98_set_is_rejected_as_kof97() {
    // Loading KOF '98's repack as '97 must fail on the sound program, not silently accept it.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../portable-kof98/.roms-local");
    if !dir.exists() {
        eprintln!("skipping: no local KOF '98 set at {}", dir.display());
        return;
    }
    let error = match RomSet::load_game(&dir, Game::Kof97) {
        Ok(_) => panic!("a KOF '98 repack must not load as KOF '97"),
        Err(e) => e,
    };
    let message = format!("{error}");
    assert!(
        message.contains("sound program") || message.contains("ADPCM") || message.contains("sprites"),
        "unexpected message: {message}"
    );
}
