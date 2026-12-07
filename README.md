# neogeo-mvs-rust

[![ci](https://github.com/wheelo/neogeo-mvs-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/wheelo/neogeo-mvs-rust/actions/workflows/ci.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![dependencies: none](https://img.shields.io/badge/dependencies-none-brightgreen.svg)](#build-and-use)
[![tests: 91](https://img.shields.io/badge/tests-91-brightgreen.svg)](#build-and-use)
[![no game data](https://img.shields.io/badge/ships%20no-game%20data-lightgrey.svg)](#legal)

> **A readable Neo Geo MVS board model in Rust, with a native 4K presentation pipeline.** One board,
> many cartridges — KOF '98, KOF '97, and the next one is a table row and a 20-line `main.rs`.

This repository is the merged form of `portable-kof98` + `portable-kof97`, which were 95% the same code:
the second was a 22-line cartridge layer on top of the first. Keeping them apart only duplicated the
presenter, the GPU filters and every fix.

| | |
|---|---|
| **Board** | `crates/neogeo/` — 68000, MVS memory map, LSPC, Z80 + YM2610, 4K upscaler, C ABI |
| **Cartridges** | `games/kof98/`, `games/kof97/` — a `Cargo.toml`, a 20-line `main.rs`, and their docs |
| **Sharing** | `app/macos/` (the presenter), `gpu/filters.metal`, `scripts/`, `docs/` |

```
crates/neogeo/src/
  cpu.rs     68000 interpreter
  bus.rs     memory map, banking, system latch, watchdog, uPD4990A calendar
  video.rs   LSPC: FIX plane, sprites, palettes
  sound.rs   sound board: 2 KiB RAM, M1/SM1 windows, command/reply latches
  z80.rs     Z80
  ym2610.rs  YM2610 (SSG, FM, ADPCM-A/B)
  upscale.rs 320x224 -> 4K (nearest / bilinear / lanczos3 / directional, linear light)
  roms.rs    cartridge specs (the `Game` enum) and ROM loading
  capi.rs    the C ABI the apps link
  cli.rs     the command line
```

## Build and use

```sh
cargo build --release --offline        # builds neogeo-mvs, kof98 and kof97
cargo test  --release --offline        # 91 board tests

./target/release/kof98 verify  /path/to/kof98          # sizes + CRC-32 of every part
./target/release/kof98 run     /path/to/kof98 --bios /path/to/bios --instructions 120000000 --shot f.png
./target/release/kof98 audio   /path/to/kof98 --bios /path/to/bios --frames 900 --wav out.wav
./target/release/kof97 selftest /path/to/kof97 --require-4k120
```

The apps:

```sh
app/macos/build.sh kof98      # -> dist/macos/kof98-rust.app
app/macos/build.sh kof97      # -> dist/macos/kof97-rust.app
```

Both apps share one presenter; the bundle identifier decides which cartridge is preferred, and each app
keeps its own `~/Library/Application Support/<name>-rust/` (config, log, default ROMs).

### Controls (PC keyboard)

| Key | Action | MVS |
|---|---|---|
| `W` `A` `S` `D` | up / left / down / right | joystick |
| `U` `I` `O` `P` | A / B / C / D | light punch / light kick / heavy punch / heavy kick |
| `8` / `9` | A+B+C / A+B+C+D | fixed combos |
| `2` | Coin | add credit |
| `3` | Start | 1P start |
| `4` | **open Settings** | — |
| `5` | **close Settings** | — |
| `=` (and keypad `+`) | Menu + | front-end "+" |
| `-` (and keypad `-`, `Esc`) | Menu − | front-end "−" |
| `1` | show / hide the info panel | — |

Directions and the four attack buttons are rebindable in Settings; the combinations above are fixed.
Any game controller macOS exposes through GameController works (d-pad or left stick, A/B/X/Y → A/B/C/D,
Menu → `+`, Options → `−`, L1/R1 → coin/start).

## Adding a cartridge

1. Add a row to the `Game` enum and its `Sizes` entry in `crates/neogeo/src/roms.rs` (file names, program
   / M1 / samples / sprites sizes, whether the P ROM is encrypted, whether the ACA repack is gzipped).
2. Add `games/<title>/Cargo.toml` + `src/main.rs`:

   ```rust
   fn main() -> std::process::ExitCode {
       neogeo_mvs::cli::run(neogeo_mvs::roms::Game::Kof99)
   }
   ```

3. Add it to the workspace `members` list.

That is the whole surface. Everything else — the CPU, the video chip, the sound board, the 4K pipeline,
the presenter, the diagnostics — is shared.

## System ROM (BIOS)

Without a BIOS the board cannot execute the cartridge: the app shows the cartridge-art preview plus the
audio self-test and says why. Drop an extracted `neogeo.zip` (or `sp-s2.sp1`, `sfix.sfix`, `sm1.sm1`,
`000-lo.lo`) in a `bios/` folder beside the ROMs, or point `KOF98_BIOS` at it. Details:
[`docs/ROMS-AND-BIOS.md`](docs/ROMS-AND-BIOS.md).

## Where the interesting documentation is

| Topic | File |
|---|---|
| Code layout, one frame's data flow, the C ABI | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| Value, positioning, comparison with MAME / FBNeo / ACA | [`docs/VALUE.md`](docs/VALUE.md) |
| The BIOS boot, stage by stage | [`docs/BIOS-BOOT.md`](docs/BIOS-BOOT.md) |
| **Audio: the twelve bugs between silent and audible** | [`docs/AUDIO-FIXES.md`](docs/AUDIO-FIXES.md) |
| YM2610 register model and what is not bit-exact | [`docs/AUDIO.md`](docs/AUDIO.md) |
| 4K pipeline | [`docs/PICTURE-4K.md`](docs/PICTURE-4K.md) |
| HD tile atlases (replacing art) | [`docs/HD-ATLAS.md`](docs/HD-ATLAS.md) |
| **The ACA build's "cannot enter the game / black screen"** | [`docs/ACA-KOF97-BLACK-SCREEN.en.md`](docs/ACA-KOF97-BLACK-SCREEN.en.md) |
| Publishing / repository checklist | [`docs/PUBLISHING.md`](docs/PUBLISHING.md), [`docs/GITHUB-SETUP.md`](docs/GITHUB-SETUP.md) |

## Status (honest)

- Board, CPU subset, LSPC (FIX + sprites), 4K pipeline, YM2610 synthesis: **work and are unit-tested**.
- BIOS boots fully; KOF '98 renders its attract screens; KOF '97 reaches MODE SELECT / character select.
- **Audio now produces sound** after the ADPCM EOS fix (`peak 5120, rms 305.2` on an early coin + start
  run). ADPCM addressing is fixed too now: the start/end registers count 256-byte units and ADPCM-B reads
  its own `$12`/`$13`, so on the same run non-zero samples rose 97,954 → 116,062 (rms 324.6 → 335.8). It has
  still not been listened to critically, and the FM melody voices may still be missing.
- Not done: a full match played through, FM sample-exactness vs `ymfm`, a frame-by-frame comparison
  against MAME.
- **KOF '98 blanks its own sprites** about 10 s in: frame ~550 still draws all 71,680 pixels, frame ~625
  draws 8,898 (the DAC-black count), while the palette *grows* from 3,013 to 3,454 entries with
  `palette_bank=0`. A VRAM write probe (`KOF98_VRAM_TRACE=1`) now records the **last eight fetch
  addresses**: the first zero into sprite Y (`$828D`, sprite 141) comes from `pc $00A968`, and the history
  `[00a85e, 00a860, …, 00a868, 00a966, 00a968]` shows an even run of code up to `$00a868` and then a jump
  to `$00a966`. The register dump at the write gives `A0=$0010ae72` (source), `A1=$003c0000` (LSPC), and
  `KOF98_WATCH_RAM=10ae70` names the culprit: cartridge `pc $00ad2e`, the `MOVE.L D0,(A0)+`/`DBRA` loop at
  `$ad2c` that clears 256 bytes at `A5+$2E70`. That loop is in the sprite-upload routine at `$ac76`, which
  reads a control byte at `A5+$2789`; a follow-up `KOF98_WATCH_CHANGE=10a789 KOF98_WATCH_MASK=03` shows
  its layer-enable low bits are `03` from ~84.7M to ~486M, so the ~frame-625 blank is **not** a
  layer-disable. Watching the buffer (`KOF98_WATCH_CHANGE=10ae70`) shows it is cleared by `$ad2e` and
  rebuilt by `$0062fc` **every frame**, past 130M — so which sprite entries stop is still open. A PC-page
  histogram (`KOF98_PC_SAMPLE=<frame>`) shows the CPU is not hung: ~78% of steps sit in `$00a1xx`, the
  main loop's per-frame busy-wait `TST.B (A5+$2785)` / `BEQ $a142`, i.e. it waits for vblank then uploads
  sprites. So the black frame is game state, not a stalled CPU. Rendering actual frames (`run --input
  <script> --shot f.png`) proves the core is correct: a scripted coin+start produces the **CONTROLS**
  screen, then the **ADVANCED** and **EXTRA** tutorials — real KOF '98 screens. The "black frame" was an
  attract/transition misdiagnosis; entering a match needs full menu navigation. Snapshots (`KOF98_SNAP_AT=<frame>,
  optional `KOF98_SNAP_PATH`) show the mode bytes `A5+$2785..$2788` identical at 550/600/700/900 while
  every sprite x-control is parked (`$be00`); diffing frame 550 vs 700 changes only ~485 bytes of
  animation scratch, no state flag. On the M1 side, the "start an ADPCM-B segment" routine at
  `$0745–$0798` (writes YM `$12–$15`, fills `$FA1D`/`$FA1E` from an IX descriptor) is never entered, so
  nothing queues a song. Work RAM still never shows a round starting (`10A83A` stays 0).
  `docs/REFERENCE-RAM-MAP.md` records the address map extracted from zengfr/romhack's MAME cheat files;
  it shows the game loops **attract** (`$10A786` in-match stays 0 through 6000 frames even after
  scripted coin+start), so the black stretches are attract and BGM never queues without a match.
  **(Superseded in v0.2.17:** the ROM-bank-select fix — `docs/AUDIO-EVENTS.md` §19 — stopped every
  `$8000-$FFFF` window reading offset 0, so the banked song pointer tables now decode; a scripted
  coin+start reaches a live match and its BGM and the post-round song play. The paragraph above is the
  historical reasoning; the current Status is the live match with music.)

## Docker (board only)

The board, the CPU, the video chip and the sound chip are portable Rust with no dependencies, so they
build and test in a plain container. The macOS app cannot (Objective-C + Metal).

```sh
docker build -t neogeo-mvs .
docker run --rm neogeo-mvs                                   # 91 board tests
docker run --rm -v "$PWD/roms:/roms" neogeo-mvs kof98 verify /roms
```

Your ROMs and BIOS are yours to mount; the image contains none.

## Legal

No game data, no BIOS, no keys. Run it on cartridges **you own**; *The King of Fighters* and *Neo Geo* are
trademarks of SNK, and this project is not affiliated with SNK or HAMSTER. MIT, see [`LICENSE`](LICENSE).
