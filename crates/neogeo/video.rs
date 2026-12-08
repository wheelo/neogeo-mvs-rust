//! The LSPC: the board's video chip, and the 320x224 picture it makes.
//!
//! Two layers matter for KOF '98:
//!
//! * the **FIX layer** — a 40x32 plane of 8x8 4bpp tiles, always in front, used for the HUD and
//!   every piece of text.
//! * the **sprite layer** — 16x16 4bpp tiles grouped into rectangles of up to 4x4 tiles, with
//!   per-sprite position, flips, palette and zoom.
//!
//! Everything is drawn into an RGBA `Frame` at the native 320x224. Nothing in this module knows
//! about 4K: that is [`crate::upscale`]'s job, and keeping the two apart is what lets the same
//! machine-exact picture be presented at 1080p, 4K or on a handheld without changing the graphics
//! the game draws.
//!
//! FIX tile format: 32 bytes, 8 rows of 4 bytes; the high nibble of a byte is the left pixel.
//! A FIX map word is `tttt pppp` (tile 0..4095, palette 0..15).
//!
//! Sprite fetch: a 16x16 tile is 128 bytes = four bitplanes of 32 bytes, and each plane row is
//! two bytes (16 pixels) with the high nibble leftmost. The VRAM side is **indirect**, as MAME
//! models it (`neogeo_spr.cpp`): the draw order comes from two 96-entry lists of *sprite numbers*
//! that alternate per scanline, the per-sprite control words live in fixed blocks addressed by
//! that number, and each sprite's 32 tile entries sit at `sprite_number * 0x40`.

use crate::bus::VRAM_FIX;
use crate::{Frame, SCREEN_H, SCREEN_W};

/// The visible area does not start at raster line 0 (MAME `neogeo_spr.h`: `NEOGEO_VBEND` = `$10`,
/// `NEOGEO_VBSTART` = `$F0`, so the visible window is raster lines 16..239 of a 264-line field).
/// The cartridge positions everything relative to that window, so output line *N* has to sample
/// raster line *N + `VBEND`*; rendering from raster 0 put the whole picture 16 lines low, which a
/// pixel comparison against MAME showed immediately (`scripts/frame-compare.py`, dx=0 dy=16).
pub const VBEND: u16 = 0x10;

/// Horizontal zoom masks, verified on hardware (MAME `neogeo_spr.cpp:zoom_x_tables`). A set bit
/// means "draw one source pixel here", MSB first.
const ZOOM_X_TABLES: [u16; 16] = [
    0x0080, 0x0880, 0x0888, 0x2888, 0x288a, 0x2a8a, 0x2aaa, 0xaaaa, 0xaaea, 0xbaea, 0xbaeb, 0xbbeb,
    0xbbef, 0xfbef, 0xfbff, 0xffff,
];

/// One 16-pixel-wide slice of a sprite on one scanline, exactly as the sprite unit produces it.
///
/// The hardware is **indirect**: two 96-entry lists (one per scanline parity) hold *sprite
/// numbers*; the per-sprite control words live in fixed blocks indexed by that number, and each
/// sprite's 32 tile entries sit at `sprite_number * 0x40`. Reading the four blocks as parallel
/// arrays (which this code used to do) makes every field garbage, which is why no sprite was
/// ever drawn.
struct SpriteSpan {
    /// Native X of the leftmost output pixel.
    x: i32,
    /// 16-bit code into the C ROM.
    code: u32,
    /// Row inside that 16x16 tile, 0..15.
    y: u32,
    /// Palette group: colour `bank * 16 + index`.
    bank: usize,
    hflip: bool,
    /// Horizontal-zoom mask; bit 15 is the leftmost output pixel (MAME `zoom_x_tables`).
    zoom_mask: u16,
}

pub struct Lspc {
    /// The line the raster is on, for effects that change mid-frame.
    pub raster_line: u16,
    /// Draw sprites, for the layer-isolation debug views.
    pub sprites_on: bool,
    pub fix_on: bool,
    /// The `000-lo.lo` ROM: the hardware's vertical-zoom table (64 KiB, indexed by
    /// `zoom_y << 8 | line`). Empty means "no zoom", which is exactly what the table holds at
    /// `zoom_y = 0xFF`, so a board without it still renders sprites.
    zoom_rom: Vec<u8>,
    /// Sprite auto-animation: the counter the hardware substitutes into tile codes, and the
    /// video-control bit that switches it off (MAME `m_auto_animation_counter` /
    /// `m_auto_animation_disabled`).
    anim_counter: u8,
    anim_disabled: bool,
}

impl Default for Lspc {
    fn default() -> Self {
        Self::new()
    }
}

impl Lspc {
    pub fn new() -> Self {
        Self {
            raster_line: 0,
            sprites_on: true,
            fix_on: true,
            zoom_rom: Vec::new(),
            anim_counter: 0,
            anim_disabled: false,
        }
    }

    /// Give the LSPC the board's `000-lo.lo`, the vertical-zoom lookup the sprite unit uses.
    pub fn set_zoom_rom(&mut self, rom: &[u8]) {
        self.zoom_rom = rom.to_vec();
    }

    /// The sprite auto-animation state for this frame (from the board).
    pub fn set_animation(&mut self, counter: u8, disabled: bool) {
        self.anim_counter = counter;
        self.anim_disabled = disabled;
    }

    /// Compose a frame from the board's VRAM, palette and the cartridge's two tile ROMs.
    ///
    /// Rendering is **per scanline** because the hardware allows it and the games rely on it: the
    /// palette RAM (and VRAM) can be rewritten inside one frame from the raster timer interrupt, so
    /// a hit flash or a transformation shows only on the lines after the write. `on_line` is called
    /// before each line with the palette the line should use; a game that changes colours mid-frame
    /// does exactly what this hook does.
    pub fn render_frame(
        &self,
        vram: &[u16],
        palette: &[u16],
        fix_rom: &[u8],
        sprite_rom: &[u8],
        mut on_line: impl FnMut(u16, &mut [u16]),
    ) -> Frame {
        let mut frame = Frame::new(SCREEN_W, SCREEN_H);
        frame.clear([0, 0, 0, 255]);
        // The palette is copied once: a mid-frame change then affects the lines after it without
        // touching the board's RAM, which is what the DAC sees.
        let mut pal = palette.to_vec();
        for line in 0..SCREEN_H as u16 {
            // `on_line` speaks output lines (that is what a raster effect schedules against); the
            // layers are evaluated in raster space, which is 16 lines further down.
            on_line(line, &mut pal);
            let raster = line + VBEND;
            if self.sprites_on {
                self.draw_sprite_line(&mut frame, vram, &pal, sprite_rom, line, raster);
            }
            if self.fix_on {
                self.draw_fix_line(&mut frame, vram, &pal, fix_rom, line, raster);
            }
        }
        frame
    }

    /// The whole-frame entry point: same code, no raster effect.
    pub fn render(
        &self,
        vram: &[u16],
        palette: &[u16],
        fix_rom: &[u8],
        sprite_rom: &[u8],
    ) -> Frame {
        self.render_frame(vram, palette, fix_rom, sprite_rom, |_, _| {})
    }

    /// Compose **from a higher-resolution tile atlas** (L3). The output frame is
    /// `(320*scale) x (224*scale)`; every tile pixel comes from the atlas when that tile was
    /// generated, otherwise the ROM decoder is used at native resolution and replicated.
    ///
    /// The existing [`render`]/[`render_frame`] are untouched, so the machine-exact 320x224
    /// picture is unchanged; this is an opt-in path used when an atlas is supplied.
    pub fn render_hd(
        &self,
        vram: &[u16],
        palette: &[u16],
        fix_rom: &[u8],
        sprite_rom: &[u8],
        hd: &crate::hd::HdAtlas,
    ) -> Frame {
        let s = hd.scale.max(1);
        let mut frame = Frame::new(SCREEN_W * s, SCREEN_H * s);
        frame.clear([0, 0, 0, 255]);
        for out_line in 0..(SCREEN_H * s) as u16 {
            if self.sprites_on {
                self.draw_sprite_line_hd(&mut frame, vram, palette, sprite_rom, hd, out_line);
            }
            if self.fix_on {
                self.draw_fix_line_hd(&mut frame, vram, palette, fix_rom, hd, out_line);
            }
        }
        frame
    }

    /// One output line of the FIX plane, sampled from the HD atlas at `hd.scale`.
    fn draw_fix_line_hd(
        &self,
        frame: &mut Frame,
        vram: &[u16],
        palette: &[u16],
        fix_rom: &[u8],
        hd: &crate::hd::HdAtlas,
        out_line: u16,
    ) {
        let s = hd.scale.max(1);
        if out_line as usize / s >= SCREEN_H {
            return;
        }
        let line = out_line as usize / s + VBEND as usize;
        let sub_y = out_line as usize % s;
        let row = line / 8;
        let py = line % 8;
        let stride = 8 * s;
        for col in 0..(SCREEN_W / 8) {
            let index = VRAM_FIX as usize + col * 32 + row;
            let Some(&word) = vram.get(index) else {
                continue;
            };
            let tile = (word & 0x0FFF) as usize;
            let bank = (word >> 12) as usize;
            let atlas_tile = hd.fix_tile(tile);
            for px in 0..8usize {
                let native = fix_tile_pixel(fix_rom, tile, px, py);
                for sx in 0..s {
                    let idx = match atlas_tile {
                        Some(t) => t[(py * s + sub_y) * stride + px * s + sx],
                        None => native,
                    };
                    if idx == 0 {
                        continue;
                    }
                    let rgb = palette_rgb(palette, bank * 16 + idx as usize);
                    frame.put(
                        (col * 8 + px) * s + sx,
                        out_line as usize,
                        [rgb[0], rgb[1], rgb[2], 255],
                    );
                }
            }
        }
    }

    /// One output line of the sprite layer, sampled from the HD atlas. Geometry is computed in
    /// **native** coordinates exactly as [`draw_sprite_line`] does, then each native pixel is
    /// expanded to an `s x s` block (sampling the HD tile's sub-pixels), so at any scale the shape
    /// is identical to the native renderer.
    fn draw_sprite_line_hd(
        &self,
        frame: &mut Frame,
        vram: &[u16],
        palette: &[u16],
        sprite_rom: &[u8],
        hd: &crate::hd::HdAtlas,
        out_line: u16,
    ) {
        let s = hd.scale.max(1);
        let native_line = out_line as usize / s;
        if native_line >= SCREEN_H {
            return;
        }
        let sub_y = out_line as usize % s;
        let raster = native_line as u16 + VBEND;
        let tile_hd = 16 * s;

        // Same spans as the native renderer, so the shape cannot drift.
        for span in self.sprite_spans(vram, raster) {
            let atlas_tile = hd.sprite_tile(span.code as usize);
            let row_hd = span.y as usize * s + sub_y;
            let mut mask = span.zoom_mask;
            let mut sx = if span.hflip { 15i32 } else { 0i32 };
            let mut out_x = span.x;
            while mask != 0 {
                if mask & 0x8000 != 0 {
                    if (0..SCREEN_W as i32).contains(&out_x) {
                        let native = sprite_tile_pixel(sprite_rom, span.code, sx as u32, span.y);
                        for sx_sub in 0..s {
                            let idx = match atlas_tile {
                                Some(t) => t[row_hd * tile_hd + sx as usize * s + sx_sub],
                                None => native,
                            };
                            if idx == 0 {
                                continue;
                            }
                            let rgb = palette_rgb(palette, span.bank * 16 + idx as usize);
                            frame.put(
                                out_x as usize * s + sx_sub,
                                out_line as usize,
                                [rgb[0], rgb[1], rgb[2], 255],
                            );
                        }
                    }
                    out_x += 1;
                }
                mask <<= 1;
                sx += if span.hflip { -1 } else { 1 };
            }
        }
    }

    /// One line of the FIX (text) plane: 40 tiles of 8x8.
    fn draw_fix_line(
        &self,
        frame: &mut Frame,
        vram: &[u16],
        palette: &[u16],
        fix_rom: &[u8],
        out_line: u16,
        line: u16,
    ) {
        let row = (line / 8) as usize;
        let py = (line % 8) as usize;
        for col in 0..(SCREEN_W / 8) {
            // Column-major: column * 32 + row.
            let index = VRAM_FIX as usize + col * 32 + row;
            let Some(&word) = vram.get(index) else {
                continue;
            };
            let tile = (word & 0x0FFF) as usize;
            let bank = (word >> 12) as usize;
            for px in 0..8usize {
                let index = fix_tile_pixel(fix_rom, tile, px, py);
                if index == 0 {
                    continue;
                }
                let rgb = palette_rgb(palette, bank * 16 + index as usize);
                frame.put(
                    col * 8 + px,
                    out_line as usize,
                    [rgb[0], rgb[1], rgb[2], 255],
                );
            }
        }
    }

    /// The spans of every sprite that covers `line`.
    ///
    /// Sprites are **not** indirect: MAME's `parse_sprites` walks sprite numbers 0..=380 itself and
    /// builds its `$8600`/`$8680` lists as an internal buffer — those words are not game data (the
    /// alternating `$0000/$FFFF` found there is the BIOS's VRAM clear). So the renderer walks the
    /// numbers directly, carrying X, zoom and height across "chained" entries (bit 6 of the Y
    /// control word), and caps the result at 96 sprites per line, as the hardware does.
    fn sprite_spans(&self, vram: &[u16], line: u16) -> Vec<SpriteSpan> {
        const MAX_SPRITES: usize = 381;
        const MAX_SPRITES_PER_LINE: usize = 96;

        let get = |i: usize| -> u16 { vram.get(i).copied().unwrap_or(0) };
        let mut spans = Vec::new();
        let (mut x, mut zoom_x) = (0i32, 0u16);
        let (mut y, mut rows, mut zoom_y) = (0i32, 0i32, 0u8);
        let mut active = 0usize;

        for sprite_number in 0..MAX_SPRITES {
            let y_control = get(0x8200 | sprite_number);
            let zoom_control = get(0x8000 | sprite_number);

            if y_control & 0x0040 != 0 {
                // Continuation of the previous sprite: it sits to the right of it.
                x = (x + zoom_x as i32 + 1) & 0x01FF;
                zoom_x = (zoom_control >> 8) & 0x0F;
            } else {
                y = 0x200 - (y_control >> 7) as i32;
                x = (get(0x8400 | sprite_number) >> 7) as i32;
                zoom_y = (zoom_control & 0xFF) as u8;
                zoom_x = (zoom_control >> 8) & 0x0F;
                rows = (y_control & 0x3F) as i32;
            }

            // `rows == 0` means "nothing here" (MAME `parse_sprites` skips it).
            if rows == 0 {
                continue;
            }
            // `rows >= 0x20` is the "sticky" form, which covers the whole screen.
            let on_line = rows >= 0x20 || (((line as i32 - y) & 0x1FF) < rows * 0x10);
            if !on_line {
                continue;
            }
            active += 1;
            if active > MAX_SPRITES_PER_LINE {
                break;
            }
            // Sprites parked in this X window are hidden.
            if (0x140..=0x1F0).contains(&x) {
                continue;
            }
            // `x > 0x1F0` wraps around to the left edge (MAME's `draw_sprites` has a separate wrap
            // branch for it): the first `0x200 - x` pixels are dropped and drawing continues from
            // screen column 0. Mapping x to a negative column lets the callers' `0..SCREEN_W` check
            // do exactly that, instead of clipping the sprite away entirely - which is what it used
            // to do, and it cost 27 pixels on two frames of the reference cross-check.
            let x = if x > 0x1F0 { x - 0x200 } else { x };

            let sprite_line = (line as i32 - y) & 0x1FF;
            let mut zoom_line = (sprite_line & 0xFF) as usize;
            let mut invert = sprite_line & 0x100 != 0;
            if invert {
                zoom_line ^= 0xFF;
            }
            if rows > 0x20 {
                // "Sticky" sprites mirror about the middle instead of repeating.
                let period = ((zoom_y as usize + 1) << 1).max(1);
                let mut zl = zoom_line % period;
                if zl > zoom_y as usize {
                    zl = period - 1 - zl;
                    invert = !invert;
                }
                zoom_line = zl;
            }

            let entry = self.zoom_entry(zoom_y, zoom_line);
            let mut sprite_y = (entry & 0x0F) as u32;
            let mut tile = (entry >> 4) as u32;
            if invert {
                sprite_y ^= 0x0F;
                tile ^= 0x1F;
            }

            let offs = (sprite_number << 6) | ((tile as usize) << 1);
            let attr = get(offs + 1);
            let mut code = (((attr as u32) << 12) & 0xF_0000) | get(offs) as u32;
            // Auto animation: substitute the frame counter into the code's low bits when the
            // sprite opts in (MAME: bit 3 = 3 bits, bit 2 = 2 bits).
            if !self.anim_disabled {
                if attr & 0x0008 != 0 {
                    code = (code & !0x0007) | (self.anim_counter & 0x07) as u32;
                } else if attr & 0x0004 != 0 {
                    code = (code & !0x0003) | (self.anim_counter & 0x03) as u32;
                }
            }
            if attr & 0x0002 != 0 {
                sprite_y ^= 0x0F;
            }

            spans.push(SpriteSpan {
                x,
                code,
                y: sprite_y,
                bank: (attr >> 8) as usize,
                hflip: attr & 0x0001 != 0,
                zoom_mask: ZOOM_X_TABLES[(zoom_x & 0x0F) as usize],
            });
        }
        spans
    }

    /// Vertical zoom lookup from `000-lo.lo`; without the ROM, "no zoom" (its `zoom_y = 0xFF` row).
    fn zoom_entry(&self, zoom_y: u8, line: usize) -> u8 {
        let index = ((zoom_y as usize) << 8) | line;
        self.zoom_rom.get(index).copied().unwrap_or(line as u8)
    }

    /// The part of each sprite that lands on `line`.
    ///
    /// Sprite pixels come from `sprite_tile_pixel` (the C-ROM layout), *not* the FIX decoder —
    /// those two have different byte orders, and using the wrong one is what makes sprites look
    /// like noise.
    fn draw_sprite_line(
        &self,
        frame: &mut Frame,
        vram: &[u16],
        palette: &[u16],
        sprite_rom: &[u8],
        out_line: u16,
        line: u16,
    ) {
        for span in self.sprite_spans(vram, line) {
            let mut mask = span.zoom_mask;
            let mut sx = if span.hflip { 15i32 } else { 0i32 };
            let mut out_x = span.x;
            while mask != 0 {
                if mask & 0x8000 != 0 {
                    if (0..SCREEN_W as i32).contains(&out_x) {
                        let index = sprite_tile_pixel(sprite_rom, span.code, sx as u32, span.y);
                        if index != 0 {
                            let rgb = palette_rgb(palette, span.bank * 16 + index as usize);
                            frame.put(
                                out_x as usize,
                                out_line as usize,
                                [rgb[0], rgb[1], rgb[2], 255],
                            );
                        }
                    }
                    out_x += 1;
                }
                mask <<= 1;
                sx += if span.hflip { -1 } else { 1 };
            }
        }
    }

    /// A grid of the cartridge's FIX (text) tiles. The 8x8 4bpp layout is unambiguous — 32 bytes,
    /// four per row, high nibble leftmost — so this sheet is the one that can be checked by eye
    /// against the game's HUD font.
    pub fn fix_sheet(fix_rom: &[u8], palette: &[u16], tiles: usize) -> Frame {
        let cols = 32usize;
        let rows = (tiles + cols - 1) / cols;
        let mut frame = Frame::new(cols * 8, rows * 8);
        frame.clear([8, 8, 16, 255]);
        for t in 0..tiles {
            let x = (t % cols) * 8;
            let y = (t / cols) * 8;
            for py in 0..8usize {
                for px in 0..8usize {
                    let index = fix_tile_pixel(fix_rom, t, px, py);
                    if index == 0 {
                        continue;
                    }
                    let rgb = palette_rgb(palette, index as usize);
                    frame.put(x + px, y + py, [rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
        frame
    }

    /// A grid of the cartridge's sprite tiles, at native resolution, for the tile-dump view.
    pub fn tile_sheet(sprite_rom: &[u8], palette: &[u16], tiles: usize) -> Frame {
        let cols = 20usize;
        let rows = (tiles + cols - 1) / cols;
        let mut frame = Frame::new(cols * 16, rows * 16);
        frame.clear([16, 16, 24, 255]);
        for t in 0..tiles {
            let x = (t % cols) * 16;
            let y = (t / cols) * 16;
            for py in 0..16 {
                for px in 0..16 {
                    let index = sprite_tile_pixel(sprite_rom, t as u32, px as u32, py as u32);
                    if index == 0 {
                        continue;
                    }
                    let rgb = palette_rgb(palette, index as usize);
                    frame.put(x + px, y + py, [rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
        frame
    }
}

/// One pixel of a 16x16 sprite tile, as a palette index (0 = transparent).
///
/// The layout is the LSPC's, cross-checked against a working implementation of the same
/// hardware (`neogeorecomp/src/video.c:83-112`, which renders KOF '97 correctly):
///
/// * a tile is **128 bytes**, and holds the **right** 8 columns first (`src + y*4`) and the
///   **left** 8 columns at `src + 0x40 + y*4`;
/// * within a half, the four bitplanes are the four bytes `p[0..4]`, with bit `x` of byte 3
///   being bit 3 of the pixel, then byte 1 -> bit 2, byte 2 -> bit 1, byte 0 -> bit 0;
/// * pixels run left to right as bit 0 up to bit 7 of each byte.
///
/// Getting any of that wrong yields plausible-looking noise, which is exactly what a tile sheet
/// is for: it makes the mistake visible in one glance.
pub fn sprite_tile_pixel(rom: &[u8], tile: u32, x: u32, y: u32) -> u8 {
    if x >= 16 || y >= 16 {
        return 0;
    }
    let base = (tile as usize).wrapping_mul(128);
    let half_off = if x < 8 { 0x40 } else { 0x00 }; // left half lives at +0x40
    let bit = if x < 8 { x } else { x - 8 };
    let row = base + half_off + (y as usize) * 4;
    let Some(p) = rom.get(row..row + 4) else {
        return 0;
    };
    (((p[3] >> bit) & 1) << 3)
        | (((p[1] >> bit) & 1) << 2)
        | (((p[2] >> bit) & 1) << 1)
        | ((p[0] >> bit) & 1)
}

/// One pixel of an 8x8 FIX tile, as a palette index.
///
/// `neogeorecomp/src/video.c:114-128`: a tile is 32 bytes; the four pixel-pair columns live at
/// byte offsets `0x10, 0x18, 0x00, 0x08`, and each byte holds two pixels with the **left one in
/// the low nibble**.
pub fn fix_tile_pixel(rom: &[u8], tile: usize, x: usize, y: usize) -> u8 {
    const COL_OFF: [usize; 4] = [0x10, 0x18, 0x00, 0x08];
    if x >= 8 || y >= 8 {
        return 0;
    }
    let byte = match rom.get(tile * 32 + COL_OFF[x / 2] + y) {
        Some(&b) => b,
        None => return 0,
    };
    if x % 2 == 0 {
        byte & 0x0F
    } else {
        byte >> 4
    }
}

/// The board's palette RAM, as the video functions expect it. Kept as a named function so the
/// fallback screen and the renderer are visibly reading the same table.
pub fn palette_ram_view(palette: &[u16]) -> Vec<u16> {
    palette.to_vec()
}

/// One palette word to RGB, exactly as the LSPC's DAC does it.
///
/// A Neo Geo colour is not plain 5:5:4. Each gun has five bits in the word plus a **shared low
/// bit** taken from elsewhere in the same word, and bit 15 is a "dark" flag that removes the DAC's
/// lowest step from all three guns. The reference implementation of this board
/// (`neogeorecomp/src/video.c:58-68`) is the source of the expressions below; the result is scaled
/// by 255/63 because each gun is treated as six bits.
/// The 5-bit -> 8-bit DAC tables, `[normal, dark]`, ported from MAME's `neogeo_v.cpp`
/// (`create_rgb_lookups` + `emu/video/resnet.cpp` `compute_resistor_weights`).
///
/// MAME does not shift-and-multiply: it models the resistor ladder that actually drives the DAC
/// ({3900, 2200, 1000, 470, 220} ohms) and scales so a full-scale code reaches 255. That is why the
/// steps are irregular (`0, 8, 14, 22, 30, ...` rather than `0, 8, 16, 24, ...`), and why 0 really is
/// black. The previous expansion was `(2*code + 1) * 255 / 63`, which was 4-8 levels too bright on
/// every channel — a pixel comparison against MAME showed it as a uniform +4..+8 offset.
const DAC_NORMAL: [u8; 32] = [
    0, 8, 14, 22, 30, 38, 44, 52, 65, 73, 79, 86, 95, 103, 109, 117, 138, 146, 152, 160, 169, 176,
    182, 190, 203, 211, 217, 225, 233, 241, 247, 255,
];
const DAC_DARK: [u8; 32] = [
    0, 8, 14, 21, 30, 38, 44, 51, 64, 71, 77, 85, 94, 101, 107, 115, 136, 144, 150, 158, 166, 174,
    180, 188, 200, 208, 214, 221, 230, 238, 244, 251,
];

pub fn palette_rgb(palette: &[u16], index: usize) -> [u8; 3] {
    let w = palette.get(index).copied().unwrap_or(0);
    let dark = ((w >> 15) & 1) as usize;
    // Bit 15 picks the dark ladder; the three 5-bit codes are bits 14/11-8 (red), 13/7-4 (green)
    // and 12/3-0 (blue), i.e. the LSB of each gun is shared from the top bits.
    let r = (((w >> 7) & 0x1E) | ((w >> 14) & 1)) as usize;
    let g = (((w >> 3) & 0x1E) | ((w >> 13) & 1)) as usize;
    let b = ((((w as u32) << 1) & 0x1E) | (((w as u32) >> 12) & 1)) as usize;
    let table = if dark == 0 { &DAC_NORMAL } else { &DAC_DARK };
    [table[r], table[g], table[b]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::VRAM_WORDS;

    /// The reference decoder, transcribed literally from `neogeorecomp/src/video.c:83-112` (a C
    /// implementation that renders KOF '97 correctly on hardware-derived data). It is deliberately
    /// written a different way from `sprite_tile_pixel` — same rule, other shape — so that the test
    /// below compares two implementations instead of one function with itself.
    fn reference_sprite_pixel(crom: &[u8], tile: usize, px: usize, py: usize) -> u8 {
        let src = &crom[tile * 128..tile * 128 + 128];
        let (half, x) = if px < 8 {
            (0x40usize, px)
        } else {
            (0usize, px - 8)
        };
        let row = half + py * 4;
        let l = [src[row], src[row + 1], src[row + 2], src[row + 3]];
        ((((l[3] >> x) & 1) << 3)
            | (((l[1] >> x) & 1) << 2)
            | (((l[2] >> x) & 1) << 1)
            | ((l[0] >> x) & 1)) as u8
    }

    #[test]
    fn a_sprite_in_the_hardware_layout_is_drawn() {
        // The sprite unit is indirect: list entry -> sprite number -> control words -> tile
        // entries. This builds exactly that and checks that `render` puts pixels where they belong.
        // (Reading the blocks as parallel arrays, which the renderer used to do, draws nothing.)
        let mut vram = vec![0u16; VRAM_WORDS];
        let n = 1usize; // sprite number

        // Sprites are addressed directly by number: sprite 1 is the first one with real geometry.
        // (The `$8600`/`$8680` "lists" are MAME-internal buffers, not game data.)
        let n = 1usize;

        // Sprite 1: Y control -> y = VBEND + 1 (`0x200 - (y_control >> 7)`), and `rows = 1` (two
        // tiles tall, so lines y..=y+31; `rows == 0` is the hardware's "always on, wrapping" case).
        // Y is a *raster* line: the visible window starts at raster VBEND, so this lands on output
        // line 1.
        vram[0x8200 | n] = (((0x200 - (VBEND as i32 + 1)) as u16) << 7) | 0x0001;
        // Zoom: zoom_y = 0xFF (no vertical zoom), zoom_x = 0x0F (1:1).
        vram[0x8000 | n] = 0x0FFF;
        // X control: x = 0x0800 >> 7 = 16.
        vram[0x8400 | n] = 0x0800;
        // Tile entry 0 of this sprite: code 0, attribute word 0 (palette bank 0, no flips).
        vram[(n << 6) | 0] = 0x0000;
        vram[(n << 6) | 1] = 0x0000;

        // A C ROM where every pixel of tile 0 is index 0xF (all four planes set).
        let sprite_rom = vec![0xFFu8; 128 * 2];
        let mut palette = vec![0u16; 16 * 16];
        palette[15] = 0x7FFF; // white at index 0xF

        let mut lspc = Lspc::new();
        lspc.set_zoom_rom(&[]); // no L0 ROM: "no zoom", which is right for zoom_y = 0xFF
        let frame = lspc.render(&vram, &palette, &[], &sprite_rom);

        // The sprite starts at raster line VBEND + 1 = output line 1, so output line 0 keeps the
        // clear colour and line 1 has 16 pixels starting at x = 16.
        let clear = [0, 0, 0, 255];
        let spans = lspc.sprite_spans(&vram, VBEND + 1);
        assert_eq!(spans.len(), 1, "one sprite should cover line 1");
        assert_eq!(spans[0].x, 16);
        assert_eq!(spans[0].code, 0);
        assert_eq!(spans[0].zoom_mask, 0xFFFF);
        assert_eq!(frame.get(16, 0), clear, "nothing above the sprite");
        assert_eq!(frame.get(15, 1), clear, "nothing left of the sprite");
        for x in 16..32 {
            assert_ne!(
                frame.get(x, 1),
                clear,
                "pixel ({x},1) should come from the sprite"
            );
        }
        assert_eq!(frame.get(31, 1), frame.get(16, 1), "one tile wide");
    }

    #[test]
    fn auto_animation_swaps_the_tile_code() {
        // A sprite whose attribute word opts into 3-bit auto-animation (bit 3): the counter replaces
        // the code's low three bits, so the sprite cycles through consecutive tiles.
        let mut vram = vec![0u16; VRAM_WORDS];
        let n = 1usize;
        vram[0x8200 | n] = (((0x200 - (VBEND as i32 + 1)) as u16) << 7) | 0x0001; // y = VBEND+1, rows = 1
        vram[0x8000 | n] = 0x0FFF; // no zoom, 1:1 horizontally
        vram[0x8400 | n] = 0x0800; // x = 16
        let offs = n << 6;
        vram[offs] = 0x0000; // code 0 (low bits replaced by the counter)
        vram[offs + 1] = 0x0008; // attr: auto-animation, 3 bits, bank 0, no flips

        // Tile 0 is palette index 1, tile 1 is index 2 (both halves: the left half of a tile lives
        // at +0x40 in its 128 bytes, the right half at +0x00).
        let mut sprite_rom = vec![0u8; 128 * 4];
        sprite_rom[0x00] = 0x01;
        sprite_rom[0x40] = 0x01;
        sprite_rom[128] = 0x02;
        sprite_rom[128 + 0x40] = 0x02;
        let mut palette = vec![0u16; 16 * 16];
        palette[1] = 0x001F; // red-ish
        palette[2] = 0x7C00; // green-ish

        let mut lspc = Lspc::new();
        lspc.set_zoom_rom(&[]);
        lspc.set_animation(0, false);
        let f0 = lspc.render(&vram, &palette, &[], &sprite_rom);
        lspc.set_animation(1, false);
        let f1 = lspc.render(&vram, &palette, &[], &sprite_rom);

        assert_ne!(
            f0.get(16, 1),
            f1.get(16, 1),
            "the counter must select a different tile"
        );

        // With the feature switched off, the counter is ignored and the code stays as written.
        lspc.set_animation(1, true);
        let off = lspc.render(&vram, &palette, &[], &sprite_rom);
        assert_eq!(
            off.get(16, 1),
            f0.get(16, 1),
            "bit 3 of $3C0006 disables it"
        );
    }

    #[test]
    fn sprite_layout_matches_the_hardware_reference() {
        // A synthetic tile where every bit is distinguishable: plane bytes 0..3 = 0x11,0x22,0x44,0x88
        // for the right half, and the complement pattern for the left half.
        let mut rom = vec![0u8; 128];
        for y in 0..16usize {
            rom[y * 4] = 0x11;
            rom[y * 4 + 1] = 0x22;
            rom[y * 4 + 2] = 0x44;
            rom[y * 4 + 3] = 0x88;
            rom[0x40 + y * 4] = 0x0F;
            rom[0x40 + y * 4 + 1] = 0xF0;
            rom[0x40 + y * 4 + 2] = 0xCC;
            rom[0x40 + y * 4 + 3] = 0xAA;
        }
        for py in 0..16usize {
            for px in 0..16usize {
                assert_eq!(
                    sprite_tile_pixel(&rom, 0, px as u32, py as u32),
                    reference_sprite_pixel(&rom, 0, px, py),
                    "pixel ({px},{py}) disagrees with the reference layout"
                );
            }
        }
    }

    /// The same cross-check over real cartridge data: every pixel of every tile in a slice of the
    /// sprite ROM, decoded by both implementations. Skipped when no local ROM set is present.
    #[test]
    fn sprite_decode_matches_reference_on_real_cartridge_data() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".roms-local/c1.bin");
        let Ok(rom) = std::fs::read(&path) else {
            eprintln!("skipping: no local sprite ROM at {}", path.display());
            return;
        };
        let tiles = (rom.len() / 128).min(4096);
        let mut checked = 0usize;
        let mut nonzero = 0usize;
        for t in 0..tiles {
            for py in 0..16usize {
                for px in 0..16usize {
                    let a = sprite_tile_pixel(&rom, t as u32, px as u32, py as u32);
                    let b = reference_sprite_pixel(&rom, t, px, py);
                    assert_eq!(a, b, "tile {t} pixel ({px},{py})");
                    checked += 1;
                    nonzero += (a != 0) as usize;
                }
            }
        }
        assert!(checked > 100_000, "only {checked} pixels checked");
        assert!(nonzero > 0, "the decode produced no opaque pixels at all");
        eprintln!("cross-checked {checked} pixels over {tiles} tiles ({nonzero} opaque)");
    }

    #[test]
    fn fix_tile_layout_matches_the_hardware_reference() {
        // Reference: `neogeorecomp/src/video.c:114-128`.
        fn reference(crom: &[u8], tile: usize, px: usize, py: usize) -> u8 {
            const COL_OFF: [usize; 4] = [0x10, 0x18, 0x00, 0x08];
            let b = crom[tile * 32 + COL_OFF[px / 2] + py];
            if px % 2 == 0 {
                b & 0x0F
            } else {
                b >> 4
            }
        }
        let mut rom = vec![0u8; 64]; // two tiles
        for (i, slot) in rom.iter_mut().enumerate() {
            *slot = (i as u8).wrapping_mul(7).wrapping_add(3);
        }
        for t in 0..2usize {
            for py in 0..8usize {
                for px in 0..8usize {
                    assert_eq!(fix_tile_pixel(&rom, t, px, py), reference(&rom, t, px, py));
                }
            }
        }
    }

    /// Mid-frame palette change: the top half of the screen must use the colour the palette had
    /// before the write, the bottom half the colour after it. That is exactly what a hit flash or a
    /// transformation does on the hardware, and it is only correct with per-scanline rendering.
    #[test]
    fn the_fix_layer_starts_at_raster_line_vbend() {
        // The visible window is raster lines `VBEND`.., so FIX row 0 (raster 0..7) is *above* the
        // screen and FIX row `VBEND / 8` = 2 is the first visible one. Rendering from raster 0 put the
        // whole picture 16 lines low; nothing pinned the origin, so the bug survived until the MAME
        // comparison (`docs/PICTURE-4K.md` §8) showed the picture was 16 lines down.
        assert_eq!(VBEND, 0x10, "MAME neogeo_spr.h: NEOGEO_VBEND");
        let mut vram = vec![0u16; VRAM_WORDS];
        // Every FIX cell defaults to tile 3 (all-transparent), so only the two cells set below draw.
        for col in 0..(SCREEN_W as usize / 8) {
            for row in 0..32usize {
                vram[VRAM_FIX as usize + col * 32 + row] = 0x0003;
            }
        }
        // Column 0, FIX row 0 -> tile 0 (white), FIX row 2 -> tile 1 (blue).
        vram[VRAM_FIX as usize + 0 * 32 + 0] = 0x0000;
        vram[VRAM_FIX as usize + 0 * 32 + 2] = 0x0001;
        let mut fix = vec![0u8; 32 * 4];
        for b in &mut fix[0..32] {
            *b = 0x11; // tile 0: every pixel index 1
        }
        for b in &mut fix[32..64] {
            *b = 0x22; // tile 1: every pixel index 2
        }
        // tile 2 and tile 3 stay zeroed: index 0, i.e. transparent.
        let mut palette = vec![0u16; 16 * 16];
        palette[1] = 0x7FFF; // white
        palette[2] = 0x000F; // blue (the low nibble is the blue gun's MSBs)
        let lspc = Lspc::new();
        let frame = lspc.render(&vram, &palette, &fix, &[]);

        let white = [255, 255, 255, 255];
        let blue = [0, 0, 247, 255];
        // Output row 0 comes from raster line 16 = FIX row 2, so it is blue, not white.
        assert_eq!(
            frame.get(0, 0),
            blue,
            "output row 0 must sample raster line VBEND"
        );
        // FIX row 0 is entirely off-screen: no white anywhere in the first 8 output rows.
        for y in 0..8usize {
            for x in 0..320usize {
                assert_ne!(
                    frame.get(x, y),
                    white,
                    "FIX row 0 lies above the visible window but was drawn at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn the_sticky_and_zoom_sprite_path_matches_the_hardware_rule() {
        // Every other sprite test uses `zoom_y = 0xFF` (no zoom) and no zoom ROM, so the vertical-zoom
        // path — the `000-lo.lo` lookup, the sticky form's mirroring about its middle, and the invert
        // toggling — had no coverage at all. This transcribes MAME `neogeo_spr.cpp` `draw_sprites`
        // literally and compares it against `sprite_spans` for every scanline of a sticky sprite.
        const ZOOM_Y: u8 = 3;
        const ROWS: i32 = 0x30; // >= 0x20: the sticky form
        let mut zoom_rom = vec![0u8; 0x10000];
        for zy in 0..0x100usize {
            for line in 0..0x100usize {
                // entry -> sprite_y = line & 0x0f, tile = line >> 4
                zoom_rom[(zy << 8) | line] = line as u8;
            }
        }

        let mut vram = vec![0u16; VRAM_WORDS];
        let n = 1usize;
        // y = 0, sticky rows, zoom_y from the control word, zoom_x = 0x0F (1:1 horizontally).
        vram[0x8200 | n] = ((0x200u16) << 7) | (ROWS as u16);
        vram[0x8000 | n] = 0x0F00 | ZOOM_Y as u16;
        vram[0x8400 | n] = 0x0800; // x = 16
                                   // Tile list: entry k holds the code word k, so `span.code` == the reference's `tile`.
        for k in 0..0x20usize {
            vram[(n << 6) | (k * 2)] = k as u16;
            vram[(n << 6) | (k * 2 + 1)] = 0x0000; // attr: no flips, no auto-animation
        }

        let mut lspc = Lspc::new();
        lspc.set_zoom_rom(&zoom_rom);

        let mut checked = 0;
        for scanline in 0..0x200i32 {
            // Reference, transcribed from MAME.
            let sprite_line = (scanline - 0) & 0x1FF;
            let mut invert = sprite_line & 0x100 != 0;
            let mut zoom_line = (sprite_line & 0xFF) as i32;
            if invert {
                zoom_line ^= 0xFF;
            }
            let period = ((ZOOM_Y as i32 + 1) << 1).max(1);
            let mut zl = zoom_line % period;
            if zl > ZOOM_Y as i32 {
                zl = period - 1 - zl;
                invert = !invert;
            }
            let entry = zoom_rom[((ZOOM_Y as usize) << 8) | (zl as usize)];
            let mut ref_y = (entry & 0x0F) as u32;
            let mut ref_tile = (entry >> 4) as u32;
            if invert {
                ref_y ^= 0x0F;
                ref_tile ^= 0x1F;
            }

            let spans = lspc.sprite_spans(&vram, scanline as u16);
            assert_eq!(
                spans.len(),
                1,
                "one sticky sprite covers every line ({scanline})"
            );
            assert_eq!(spans[0].y, ref_y, "sprite_y at scanline {scanline}");
            assert_eq!(spans[0].code, ref_tile, "tile at scanline {scanline}");
            checked += 1;
        }
        assert_eq!(checked, 0x200);
    }

    #[test]
    fn a_sprite_past_x_1f0_wraps_to_the_left_edge() {
        // MAME's `draw_sprites` has a separate wrap branch: for `x > 0x1f0` the first
        // `0x200 - x` pixels are dropped and drawing continues from screen column 0. Clipping such a
        // sprite away instead cost 27 pixels on two frames of the reference cross-check.
        let mut vram = vec![0u16; VRAM_WORDS];
        let n = 1usize;
        // x = 0x1FA -> the first 6 of 16 pixels fall off the right edge, the other 10 draw at 0..9.
        vram[0x8200 | n] = (((0x200 - (VBEND as i32 + 1)) as u16) << 7) | 0x0001;
        vram[0x8000 | n] = 0x0FFF; // no zoom, 1:1
        vram[0x8400 | n] = 0x1FA << 7;
        vram[(n << 6) | 0] = 0x0000;
        vram[(n << 6) | 1] = 0x0000;
        let sprite_rom = vec![0xFFu8; 128 * 2];
        let mut palette = vec![0u16; 16 * 16];
        palette[15] = 0x7FFF;
        let mut lspc = Lspc::new();
        lspc.set_zoom_rom(&[]);
        let frame = lspc.render(&vram, &palette, &[], &sprite_rom);

        let lit = [0, 0, 0, 255];
        // Column 0 comes from the 7th source pixel, which exists - the sprite is not clipped away.
        assert_ne!(
            frame.get(0, 1),
            lit,
            "a sprite at x=0x1FA must wrap onto the left edge, not vanish"
        );
        // Ten of the sixteen pixels land on screen (0..=9), the rest wrap past 0x1FF and are dropped.
        let on_screen = (0..320).filter(|&x| frame.get(x, 1) != lit).count();
        assert_eq!(on_screen, 10, "0x200 - 0x1FA = 6 pixels are dropped, 10 remain");
    }

    #[test]
    fn a_palette_write_affects_only_the_lines_after_it() {
        let mut lspc = Lspc::new();
        let mut vram = vec![0u16; 0x10000];
        // Every FIX tile is tile 0, palette bank 0.
        for i in 0..(40 * 32) {
            vram[VRAM_FIX as usize + i] = 0;
        }
        // Tile 0 = solid index 1.
        let mut fix = vec![0u8; 32];
        for b in fix.iter_mut() {
            *b = 0x11; // low nibble = pixel index 1, high nibble = 1 as well
        }
        // Palette entry 1 starts red.
        let mut palette = vec![0u16; 16 * 2];
        palette[1] = 0x001F; // blue-ish in the 0x0GBR layout is low bits; use explicit values below
        palette[1] = 0x7800; // red (R field high)
        let before = palette_rgb(&palette, 1);
        let mut after_palette = palette.clone();
        after_palette[1] = 0x0078; // blue
        let after = palette_rgb(&after_palette, 1);
        assert_ne!(
            before, after,
            "the two colours must differ for this test to mean anything"
        );

        let frame = lspc.render_frame(&vram, &palette, &fix, &[], |line, pal| {
            if line == 112 {
                pal[1] = after_palette[1]; // the raster interrupt writes the palette mid-frame
            }
        });
        assert_eq!(
            frame.get(160, 20),
            [before[0], before[1], before[2], 255],
            "line 20 must be pre-change"
        );
        assert_eq!(
            frame.get(160, 200),
            [after[0], after[1], after[2], 255],
            "line 200 must be post-change"
        );
    }

    #[test]
    fn palette_expansion_matches_the_dac() {
        // The values are MAME's resistor-ladder DAC (`neogeo_v.cpp` `create_rgb_lookups`), not a
        // shift: the steps are 0, 8, 14, 22, 30, ... and a zero code is true black on both ladders.
        let mut pal = vec![0u16; 4];
        pal[0] = 0x0000;
        assert_eq!(palette_rgb(&pal, 0), [0, 0, 0], "zero code is black");
        // dark = 1 and every gun 0 -> the dark ladder, also black.
        pal[1] = 0x8000;
        assert_eq!(palette_rgb(&pal, 1), [0, 0, 0]);
        // Code 1 on the red gun only: bit 14 is red's shared LSB.
        pal[2] = 0x4000;
        assert_eq!(palette_rgb(&pal, 2), [DAC_NORMAL[1], 0, 0]);
        assert_eq!(DAC_NORMAL[1], 8, "the second DAC step is 8, not 16");
        // Full white in this format: all five-bit fields set and the shared low bits clear.
        pal[3] = 0x7FFF;
        assert_eq!(palette_rgb(&pal, 3), [255, 255, 255]);
    }

    /// An HD atlas at scale 1 must reproduce the native renderer exactly, so the opt-in path can
    /// never disagree with the machine-exact picture.
    #[test]
    fn hd_render_at_scale_one_matches_native() {
        let mut fix = vec![0u8; 32 * crate::hd::FIX_TILES];
        for (i, b) in fix.iter_mut().enumerate() {
            if i < 32 {
                *b = (i as u8).wrapping_mul(11).wrapping_add(1);
            }
        }
        let spr = vec![0u8; 128 * 4];
        let atlas = crate::hd::HdAtlas::from_rom(&spr, &fix, 1, false);

        let mut vram = vec![0u16; VRAM_WORDS];
        // One FIX cell at column 0, row 0: tile 0, palette bank 0.
        vram[VRAM_FIX as usize] = 0x0000;
        let mut pal = vec![0u16; 16 * 16];
        for i in 0..16 {
            pal[i] = (i as u16) * 0x0421;
        }
        let lspc = Lspc::new();
        let a = lspc.render(&vram, &pal, &fix, &spr);
        let b = lspc.render_hd(&vram, &pal, &fix, &spr, &atlas);
        assert_eq!((a.width, a.height), (b.width, b.height));
        assert_eq!(a.rgba, b.rgba, "scale-1 HD must equal the native renderer");
    }

    /// At scale S each source pixel becomes an S×S block of the same colour.
    #[test]
    fn hd_render_replicates_pixels_in_blocks() {
        let mut fix = vec![0u8; 32 * crate::hd::FIX_TILES];
        // Tile 0, row 0, columns: give a gradient across x so blocks are distinguishable.
        for px in 0..8usize {
            let byte = 0x10 | (px as u8 + 1);
            let off = [0x10, 0x18, 0x00, 0x08][px / 2];
            fix[off] = byte;
        }
        let spr = vec![0u8; 128 * 4];
        let s = 4usize;
        let atlas = crate::hd::HdAtlas::from_rom(&spr, &fix, s, false);
        let vram = vec![0u16; VRAM_WORDS];
        let mut pal = vec![0u16; 16 * 16];
        for i in 0..16 {
            pal[i] = (i as u16) * 0x0421;
        }
        let lspc = Lspc::new();
        let f = lspc.render_hd(&vram, &pal, &fix, &spr, &atlas);
        assert_eq!(f.width, SCREEN_W * s);
        // The top-left SxS block must be one colour.
        let p0 = f.get(0, 0);
        for y in 0..s {
            for x in 0..s {
                assert_eq!(f.get(x, y), p0, "block must be uniform at ({x},{y})");
            }
        }
    }
}
