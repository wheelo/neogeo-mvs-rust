//! HD tile atlases: replace the cartridge's 8x8/16x16 tiles with higher-resolution
//! versions, *per tile*, so the original animation frames and sprite lists are untouched.
//!
//! This is the "L3" step of the 4K story (see `docs/BIOS-BOOT.md` §12): the ordinary
//! pipeline upscales the finished 320x224 picture; this one raises the resolution of the
//! **source tiles** before compositing, which is the only way to add real detail.
//!
//! ## What is stored, and why indices instead of colours
//!
//! Each HD tile holds one byte per pixel — the **palette index**, not an RGB colour. The
//! renderer looks the colour up at draw time, so a sprite keeps its per-costume palette
//! (`A/B/C/D` colours) exactly as on hardware. Baking RGB into the atlas would look right
//! for one costume and wrong for the rest; that trade-off is documented in
//! `tools/README-hd-atlas.md`.
//!
//! ## Feasibility, honestly
//!
//! * **Nearest-neighbour baseline** (what [`HdAtlas::from_rom`] builds) is exact and free:
//!   it reproduces the art at N×N and proves the plumbing.
//! * **Real detail** needs either a hand-repainted index atlas, or an AI/RGB pass. RGB
//!   output cannot preserve palette swaps, so an RGB mode must bake `palette × index` per
//!   sprite; that is a documented extension, not implemented here.
//! * Guaranteeing "the character does not drift" is a review process: render each
//!   animation frame from the atlas and compare against the original (the `hd-sheet`
//!   command is the start of that workflow).

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::video::{fix_tile_pixel, sprite_tile_pixel};

/// File magic: "HDT" + version 1.
const MAGIC: &[u8; 4] = b"HDT1";

/// Cartridge tile counts for the two layers this model draws.
pub const SPRITE_TILES: usize = 4096 * 16; // 64 MiB / 128 bytes per 16x16 tile
pub const FIX_TILES: usize = 4096; // 128 KiB / 32 bytes per 8x8 tile

/// A higher-resolution replacement for the ROM's tiles, one index map per tile.
pub struct HdAtlas {
    /// Integer upscale factor (1 = native; 4 means each 8x8 tile becomes 32x32).
    pub scale: usize,
    /// Sprite layer: `SPRITE_TILES` blocks of `(16*scale)^2` bytes.
    pub sprite: Vec<u8>,
    /// Fix layer: `FIX_TILES` blocks of `(8*scale)^2` bytes.
    pub fix: Vec<u8>,
}

impl HdAtlas {
    pub fn sprite_stride(&self) -> usize {
        self.scale * 16
    }
    pub fn fix_stride(&self) -> usize {
        self.scale * 8
    }

    /// The HD index map for one sprite tile, or `None` if it was not generated.
    pub fn sprite_tile(&self, tile: usize) -> Option<&[u8]> {
        let n = self.sprite_stride() * self.sprite_stride();
        let off = tile.checked_mul(n)?;
        self.sprite.get(off..off + n)
    }

    /// The HD index map for one FIX tile.
    pub fn fix_tile(&self, tile: usize) -> Option<&[u8]> {
        let n = self.fix_stride() * self.fix_stride();
        let off = tile.checked_mul(n)?;
        self.fix.get(off..off + n)
    }

    /// Build a nearest-neighbour atlas from the cartridge: decode each tile's palette
    /// indices once and replicate every pixel `scale`×`scale`. This is the baseline an
    /// artist or an AI pass then edits tile by tile.
    pub fn from_rom(sprite_rom: &[u8], fix_rom: &[u8], scale: usize, with_sprites: bool) -> Self {
        let scale = scale.max(1);
        let mut atlas = HdAtlas {
            scale,
            sprite: Vec::new(),
            fix: Vec::new(),
        };
        let ss = atlas.sprite_stride();
        let fs = atlas.fix_stride();
        if with_sprites {
            atlas.sprite.reserve(ss * ss * SPRITE_TILES);
            for t in 0..SPRITE_TILES {
                for y in 0..16u32 {
                    for _sy in 0..scale {
                        for x in 0..16u32 {
                            let idx = sprite_tile_pixel(sprite_rom, t as u32, x, y);
                            for _ in 0..scale {
                                atlas.sprite.push(idx);
                            }
                        }
                    }
                }
            }
            debug_assert_eq!(atlas.sprite.len(), ss * ss * SPRITE_TILES);
        }
        atlas.fix.reserve(fs * fs * FIX_TILES);
        for t in 0..FIX_TILES {
            for y in 0..8 {
                for _sy in 0..scale {
                    for x in 0..8 {
                        let idx = fix_tile_pixel(fix_rom, t, x, y);
                        for _ in 0..scale {
                            atlas.fix.push(idx);
                        }
                    }
                }
            }
        }
        debug_assert_eq!(atlas.fix.len(), fs * fs * FIX_TILES);
        atlas
    }

    /// Write the container: magic, u32 scale, u32 sprite_stride, u32 fix_stride,
    /// u32 sprite_len, u32 fix_len, then the raw index maps (big-endian lengths).
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let mut f = fs::File::create(path)?;
        f.write_all(MAGIC)?;
        let mut hdr = [0u8; 20];
        hdr[0..4].copy_from_slice(&(self.scale as u32).to_be_bytes());
        hdr[4..8].copy_from_slice(&(self.sprite_stride() as u32).to_be_bytes());
        hdr[8..12].copy_from_slice(&(self.fix_stride() as u32).to_be_bytes());
        hdr[12..16].copy_from_slice(&(self.sprite.len() as u32).to_be_bytes());
        hdr[16..20].copy_from_slice(&(self.fix.len() as u32).to_be_bytes());
        f.write_all(&hdr)?;
        f.write_all(&self.sprite)?;
        f.write_all(&self.fix)?;
        Ok(())
    }

    pub fn read(path: &Path) -> io::Result<Self> {
        let mut f = fs::File::open(path)?;
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not an HDT1 atlas",
            ));
        }
        let mut hdr = [0u8; 20];
        f.read_exact(&mut hdr)?;
        let be = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let scale = be(&hdr[0..4]);
        let sstride = be(&hdr[4..8]);
        let fstride = be(&hdr[8..12]);
        let slen = be(&hdr[12..16]);
        let flen = be(&hdr[16..20]);
        if scale == 0 || sstride != scale * 16 || fstride != scale * 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad atlas header",
            ));
        }
        let mut sprite = vec![0u8; slen];
        let mut fix = vec![0u8; flen];
        f.read_exact(&mut sprite)?;
        f.read_exact(&mut fix)?;
        Ok(HdAtlas { scale, sprite, fix })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_rom_nearest_and_roundtrip() {
        // One FIX tile of alternating 1/2 nibbles, one sprite tile of 3/4.
        let mut fix = vec![0u8; 32 * FIX_TILES];
        fix[0] = 0x12;
        let mut spr = vec![0u8; 128 * 4];
        // Sprite tile 0 first byte: planes... just ensure some non-zero index exists.
        spr[0] = 0x30;
        let atlas = HdAtlas::from_rom(&spr, &fix, 4, true);
        assert_eq!(atlas.scale, 4);
        assert_eq!(atlas.sprite_stride(), 64);
        assert_eq!(atlas.fix_stride(), 32);
        let t = atlas.fix_tile(0).unwrap();
        // Verify the nearest-neighbour property directly (fix_tile_pixel is column-major with a
        // low-nibble-first order, so hand-computing the expected byte is error-prone):
        // hd[y*stride + x] must equal the source pixel at (x/scale, y/scale).
        for y in 0..atlas.fix_stride() {
            for x in 0..atlas.fix_stride() {
                let want = crate::video::fix_tile_pixel(&fix, 0, x / 4, y / 4);
                assert_eq!(t[y * atlas.fix_stride() + x], want, "at ({x},{y})");
            }
        }
        // And the atlas is not trivially empty.
        assert!(t.iter().any(|&v| v != 0));
        // Round trip through the container.
        let path = std::env::temp_dir().join("hdtest.hdat");
        atlas.write(&path).unwrap();
        let back = HdAtlas::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(back.scale, 4);
        assert_eq!(back.fix, atlas.fix);
        assert_eq!(back.sprite, atlas.sprite);
    }
}
