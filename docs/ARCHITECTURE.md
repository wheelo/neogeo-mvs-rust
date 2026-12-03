# Architecture: a board you can read

> This document describes **how the code is put together** and what happens to one frame between the
> cartridge ROM and a 4K display. The hardware evidence (registers, addresses, timing) is in
> [`BIOS-BOOT.md`](BIOS-BOOT.md) and in the README's "How far the real BIOS gets today".

## 1. Layers

```mermaid
flowchart TB
    subgraph inputs["Input: your own files"]
        ROM["Cartridge ROM<br/>p1/m1/s1/v1..v4/c1..c8<br/>(MAME or ACA layout)"]
        BIOS["System ROM (BIOS)<br/>sp-s2.sp1 + sfix + sm1 + 000-lo.lo"]
    end

    subgraph board["Board model (Rust, no dependencies)"]
        ROMS["roms.rs<br/>load / verify / KOF98 decrypt / protection"]
        CPU["cpu.rs<br/>68000 interpreter"]
        BUS["bus.rs<br/>memory map · banking · system latch · watchdog · calendar"]
        LSPC["video.rs<br/>LSPC: FIX text + sprites + palettes"]
        SND["sound.rs + z80.rs + ym2610.rs<br/>Z80 driver + YM2610"]
    end

    subgraph outputs["Output"]
        NATIVE["320×224 RGBA<br/>the arcade's native frame"]
        UP["upscale.rs / gpu/filters.metal<br/>nearest · bilinear · lanczos3 · directional"]
        SCREEN["3840×2160 @120 Hz<br/>linear light · letterbox"]
    end

    ROM --> ROMS
    BIOS --> BUS
    ROMS --> BUS
    CPU <--> BUS
    BUS --> LSPC
    BUS --> SND
    LSPC --> NATIVE
    NATIVE --> UP --> SCREEN
```

| File | Responsibility | The part that matters |
|---|---|---|
| `src/roms.rs` | identify the cartridge, verify sizes, read the BIOS | KOF '98's P ROM is **encrypted**; `decrypt_kof98` is a faithful port of MAME's `prot_kof98.cpp` |
| `src/cpu.rs` | 68000 interpreter | only what the MVS uses, but the flags are exact — `ORI #imm,SR`, `MOVEM`, `ADDX`, BCD |
| `src/bus.rs` | 24-bit address space | banking `$2FFFF0`, system latch `$3A0000`, watchdog `$300001`, uPD4990A calendar, open bus (`unmapped_r`) |
| `src/video.rs` | LSPC | FIX plane is column-major (`col*32+row`, VRAM `$7000`), sprites are addressed by number directly, rendered per scanline |
| `src/sound.rs` | sound board | 2 KiB RAM at `$F800-$FFFF`, four M1 windows, `$320000` command/reply latches |
| `src/z80.rs` | Z80 | main table plus `CB/ED/DD/FD`; the `LDIR/CPIR` flag semantics are what lets the BIOS driver's self-test pass |
| `src/ym2610.rs` | sound chip | SSG + 4-operator FM (6 ch / 8 algorithms) + ADPCM-A/B |
| `src/upscale.rs` | 4K upscaling | linear light, separable, multi-threaded; it is the reference the GPU shaders are compared with |
| `src/capi.rs` | C ABI | Rust produces frames, the platform owns the window and the 4K pass; crash log and "why the board is idle" live here |
| `gpu/filters.metal` | GPU filters | the same four filters as `upscale.rs`, checked feature by feature |

## 2. One frame's data flow

```mermaid
sequenceDiagram
    participant DL as display link
    participant App as presenter.m
    participant C as capi.rs
    participant CPU as 68000
    participant L as LSPC
    participant GPU as Metal

    DL->>App: next display frame
    App->>C: kof98_render_native(out)  — only when the board frame is due
    C->>CPU: run one frame's budget (~200,000 cycles)
    CPU->>CPU: VRAM / palette / cartridge accesses
    C->>L: render(vram, visible_palette, fix, sprites)
    L-->>C: 320×224 RGBA
    C-->>App: copy into out
    App->>GPU: upload the 320×224 texture
    GPU-->>DL: fullscreen triangle + filter -> 4K
```

A frame's budget is **200,000 68k cycles** (12 MHz ÷ 59.19 Hz). That is also the boundary between "board
frames" and "display frames": the display may run at 120 Hz, but the game logic advances at the arcade's
own rate (the presenter paces it at 59.19 Hz and re-presents the last frame in between).

## 3. Why "native frame + GPU upscale" instead of drawing the game on the GPU

- **Verifiable**: the CPU path's 320×224 frame is the single source of truth; `compare` and `selftest` use
  it as the reference. The GPU only does "enlarge this picture", so the blast radius of a GPU bug is small.
- **Portable**: swapping Metal for D3D11 or WGSL does not touch the board, and rewriting the board does not
  touch the presentation layer.
- **Honest**: 4K here is **upscaling**, not redrawing. A true redraw needs HD art atlases (the L3 skeleton in
  `HD-ATLAS.md`).

## 4. The C ABI (the only cross-language boundary)

```c
Kof98 *kof98_create(const char *roms);          // a directory with ROMs and optionally bios/
void   kof98_free(Kof98 *);
int    kof98_render_native(Kof98 *, uint8_t *out);   // 320*224*4
void   kof98_set_pad(Kof98 *, uint16_t bits);        // MVS active-low bits
int    kof98_cartridge(Kof98 *);                     // 0 = '98, 1 = '97
void   kof98_set_speed(Kof98 *, float);
const char *kof98_idle_reason(Kof98 *);              // "why is it black" always has an answer
int    kof98_audio_second(Kof98 *, int16_t *out);    // 48 kHz stereo
```

No generated headers, no Rust types crossing the boundary: the platform layer needs these eight symbols.

## 5. Build outputs

| Target | Command | Artifact |
|---|---|---|
| CLI / tests | `cargo build --release --offline` | `target/release/portable-kof98` |
| Static library (linked by the apps) | the same (`crate-type` includes `staticlib`) | `target/release/libportable_kof98.a` |
| macOS app | `app/macos/build.sh` | `dist/macos/kof98-rust.app` |
| iOS app | `app/ios/build.sh` | needs your own signing |
| Windows | `app/windows/build.ps1` | D3D11 presenter |
