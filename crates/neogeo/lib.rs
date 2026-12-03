//! The King of Fighters '98, rebuilt in Rust.
//!
//! The pieces, from the bottom up:
//!
//! * [`cpu`] – a Motorola 68000 interpreter, the CPU the MVS board actually runs.
//! * [`bus`] – the board's memory map: work RAM, palette RAM, the LSPC video registers and VRAM,
//!   the Z80 side of the sound system, the two controller ports and the cartridge bank selector.
//! * [`video`] – the LSPC: sprite and fix-layer tiles, palettes and the raster, producing the
//!   arcade's native 320x224 picture.
//! * [`upscale`] – that picture brought to 4K: nearest, bilinear, Lanczos-3 and a directional
//!   (edge-aware) filter, all in linear light.
//! * [`hd`] – L3: per-tile HD atlases, so the picture can gain real detail instead of only
//!   being enlarged.
//! * [`review`] – frame-indexed input scripts and the `hd-check` review checklist.
//! * [`audio`] – the YM2610 side: ADPCM-A and ADPCM-B sample playback plus the SSG square waves.
//! * [`roms`] – ROM set discovery and CRC-32 verification, the thing that decides whether the
//!   files on disk are really KOF '98.
//! * [`util`] – the PNG and WAV writers (no crates, so the whole project builds offline).
//!
//! See `docs/PICTURE-4K.md` for how 320x224 becomes 3840x2160, and `README.md` for the state of
//! each piece.

pub mod audio;
pub mod bus;
pub mod capi;
pub mod cli;
pub mod cpu;
pub mod hd;
pub mod palettes;
pub mod review;
pub mod roms;
pub mod sound;
pub mod upscale;
pub mod util;
pub mod video;
pub mod ym2610;
pub mod z80;

pub use bus::Mvs;
pub use cpu::M68k;
pub use roms::RomSet;
pub use upscale::{Filter, Scaling};
pub use video::Lspc;

/// The arcade's visible picture, in pixels. The MVS raster is 320x224 (NTSC) and KOF '98 draws
/// nothing outside that; the board can also show a wider 320x240 area on PAL, which this project
/// does not model.
pub const SCREEN_W: usize = 320;
pub const SCREEN_H: usize = 224;

/// A finished frame: 8-bit RGBA, top row first.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl Frame {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            rgba: vec![0; width * height * 4],
        }
    }

    pub fn clear(&mut self, rgba: [u8; 4]) {
        for px in self.rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
    }

    #[inline]
    pub fn put(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = (y * self.width + x) * 4;
            self.rgba[i..i + 4].copy_from_slice(&rgba);
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        if x < self.width && y < self.height {
            let i = (y * self.width + x) * 4;
            [
                self.rgba[i],
                self.rgba[i + 1],
                self.rgba[i + 2],
                self.rgba[i + 3],
            ]
        } else {
            [0, 0, 0, 255]
        }
    }
}
