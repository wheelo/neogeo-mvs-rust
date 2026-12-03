# Changelog

Dates are the day the change landed in this tree. This project ships **no game data**, ever.

## [Unreleased]

### Fixed
- **Player-1 byte reads were byte-swapped.** `read8($300000)` returned the **high** byte of the 16-bit pad
  word (start/coin) instead of the joystick + A/B/C/D byte the game reads there (reference `io.c`:
  `$300000` even → `~p1`; `$300001`/`$340001` are DIPs). So every direction/button read was garbage —
  menus could not be navigated. Fixed for `$300000`/`$340000` (even). Effect: `A` now advances past the
  attract how-to-play (previously ignored). Verified with `KOF98_SHOTS`: with `A` the flow leaves the
  how-to-play cards for the next screen (still `$10A786 == 0`, so not yet a live match — the next screen
  comes up black, which is the current open lead; BGM still needs a real match).
- **ADPCM played from the wrong place and stopped early.** The YM2610's ADPCM-A/B start/end registers are
  in **256-byte units** (ymfm builds both engines with `address_shift = 8`), but the model hard-coded
  `<< 1` — only the first 128 KiB of the 16 MiB sample ROM was addressable, so a `start=$0000 end=$ffff`
  segment ("the whole ROM") hit EOS after 128 KiB. ADPCM-B key-on also read its start from the **SSG**
  registers instead of its own `$12`/`$13`. Fixed both; pinned by
  `ym2610::tests::adpcm_{a,b}_start_register_counts_256_byte_units`. On a 3000-frame coin+start run,
  non-zero audio samples rose 97,954 → 116,062 (rms 324.6 → 335.8).
- **The macOS app could not play any audio at all.** The presenter built one 1-second `AVAudioPCMBuffer` of
  **int16 interleaved** PCM and looped it through an `AVAudioPlayerNode`; that combination was silent, and
  even when it works it is a canned self-test, never the game. Audio is now an `AVAudioSourceNode` with a
  48 kHz stereo **float32** ring buffer: the presenter pushes one board frame's worth (811 samples) each
  time it advances the board, so the game's own mix is played, and the self-test tone loops only while the
  board is idle. Verified in the log: `audio out 48000 Hz, 2 ch, engine running=1` and
  `audio first slice: self-test, rms 29.8`. New C ABI: `kof98_audio_render`, `kof98_audio_idle`;
  `KOF98_AUDIO=selftest` forces the tone (useful to prove the speakers and the path work).
- **`$28` FM key-on was decoded one slot short.** The driver keys slots individually (`$28 = $06`), but the
  chip model only looked at bit 3 / bit 7, so `fm_keyons` stayed 0 for KOF '98 and every FM channel stayed
  silent. Key-on is now per slot (any low-nibble bit keys the low channel, the high nibble `ch + 3`).
  `fm_keyons` goes 0 → 1 on KOF '98.
- **No keyboard input reached the game at all.** The window's content view (`KofMetalView`) is a plain
  `NSView`, which cannot become first responder, and `KofApp` is only an application delegate — not in the
  responder chain. So key events went to `NSWindow` and nothing consumed them: `1`, `2`, `3`, `4`, `WASD`,
  `UIOP` were all dead. The app now installs a **local event monitor** for key down/up (independent of the
  first responder), the view accepts focus and forwards keys, and `KOF98_KEYTEST="code:atSec:holdMs,..."`
  presses keys through the same path headlessly.
- **An old `config.json` silently overrode the new default keys.** The settings file stores bindings and
  `load` applied all of them, so a file written by an earlier build (J/K/U/I, Return, Tab) kept
  `2`/`3` unbound even after the board-side coin/start fix. The file now carries `"version": 2`; older
  files are ignored (new defaults win) and rewritten. `filter` / `linear_light` are read back too.
- **The game ran at the display's refresh rate instead of the arcade's.** The presenter advanced the board one
  frame per `CADisplayLink` tick, so on a 120 Hz panel the game ran at **2x speed** (HUD showed `FPS 120`).
  Board frames are now paced by wall clock at **59.19 Hz** (the MVS rate) and the last frame is
  re-presented in between, so the picture still updates at the panel's rate while the game keeps its own
  speed. `Run speed` still means cycles per board frame (0.5x / 1.5x / 2x). Verified: HUD reads `FPS 59`,
  592 board frames in 10 s.
- **Coin (2) and Start (3) did nothing in the apps.** `Mvs::p1` is only the direction/button word
  (`$300000`/`$340000`); coin, start and select are read from `$320001`/`$380001`, which go through
  `pads1` — and `pads1` was filled **only** by the CLI's input script, never by `kof98_set_pad`. So both
  apps saw `pads1.coin == false` forever. `kof98_set_pad` now calls the new `Mvs::set_p1_bits`, which
  decodes the same mask into `pads1`; pinned by `bus::tests::coin_start_and_select_reach_the_status_bytes`.
  Verified end to end: KOF '97 now reaches **MODE SELECT (ADVANCED / EXTRA)** from a scripted coin + start
  through the app's own path.
- **KOF '98 no longer stalls reading `$3C6704`.** MAME mirrors the LSPC register window across
  `$3C0000-$3DFFFF` (`map(0x3c0000, 0x3c0007).mirror(0x01fff8)`); this model only decoded the first
  page, so the cart's read was reported as unmapped and the board stopped
  (`stopped after 115118882 instructions`).
- **The presenter no longer freezes on one still image.** `capi::tick` treated `Mvs::unmapped` as
  sticky: after a single unmodelled read every later frame stopped after one instruction. It is now
  reported once and cleared (the board continues with the open-bus value; without a system ROM it
  still exits early).
- **The app now runs the sound board's real program.** `capi` never called `Mvs::set_sound_roms`, so
  the Z80 had no code at all and the BIOS driver's RAM self-test "failed" at `$0EB7`. The cartridge
  `M1` and the BIOS `sm1.sm1` are handed to the board now; `audio` output is non-zero.

### Added
- **VRAM blanking probe records a PC *history*, not one address.** `KOF98_VRAM_TRACE=1` now prints the last
  eight fetch addresses (a ring in `cpu.rs`, pushed from `Bus::set_cpu_pc`), oldest-first, next to the PC
  that first zeroes the sprite/FIX blocks — enough to tell "jumped into empty cartridge space" from
  "already sliding through NOPs". `KOF98_VRAM_TRACE=1` now also dumps the whole 68k register file at that
  write (`A0`/`A1` name the copy's source and destination), and `KOF98_WATCH_RAM=<hex>` reports the
  cartridge PC that first zeroes that work-RAM address after the boot clear. `KOF98_WATCH_CHANGE=<hex>`
  (with `KOF98_WATCH_MASK` / `KOF98_WATCH_FROM`) logs every change of a work-RAM byte. Together they traced
  the KOF '98 blank to the sprite-upload routine's `$ad2c` clear loop on `A5+$2E70`; a masked
  `KOF98_WATCH_CHANGE=10a789 KOF98_WATCH_MASK=03` then showed the layer-enable bits stay `03` from ~84.7M to
  ~486M, so the blank is **not** a layer-disable. `KOF98_PC_SAMPLE=<frame>` then shows the CPU is not hung
  (~78% of steps are the per-frame vblank busy-wait at `$a142`), so the black frame is game state.
  `KOF98_SNAP_AT=<frame>` (+ `KOF98_SNAP_PATH`) dumps key state / all of work RAM at a frame for the
  baseline diff; at 550/600/700/900 the mode bytes are identical and every sprite x-control is parked.
  Rendering with `run --input <script> --shot f.png` then shows the **CONTROLS**, **ADVANCED** and
  **EXTRA** tutorial screens after a scripted coin+start, so the core renders and advances correctly and
  the earlier "black frame / stops submitting sprites" reading was a misdiagnosis (no match had started).
  Confirmed with `run --shot`: frame ~600 is the **INSERT COIN** title (black background); `coin` sets
  `$D00034=1`, `start` consumes it and transitions, but reaching a match still needs the exact menu
  sequence. `KOF98_POKE=<addr>:<val>[,...]` is a debug cheat writer (ignores the backup lock) for this.
  `KOF98_SHOTS=<f1,f2,...>` renders those frames in one run (dense trace). Findings: after `start` the
game cycles HOW TO PLAY / CONTROLS / ADVANCED / EXTRA (attract how-to-play), not a live match; and
`$D00034` is a **backup-RAM cell the BIOS write-tests** — poking it shows "BACKUP RAM ERROR / 0D00034
WRITE 5555 READ 9955", so it is not the MVS credit the start logic reads. Locating the true credit
variable (what drives PRESS START vs INSERT COIN) is the remaining step before a live match and BGM.
- **`1` info panel** (semi-transparent, above the Metal layer): FPS, drawable size, filter, run speed,
  frame count and the hotkey list. `KOF98_HUD=1` starts it visible.
- `KOF98_SHOT_UI=<png>`: write the window's **view tree** (so the panel is included) to a PNG at
  `KOF98_SHOT_AT` seconds — AppKit renders it, so no screen-recording permission is needed.
- **Controls**: `U I O P` = A/B/C/D, `2` = coin, `3` = start, `8` = A+B+C, `9` = A+B+C+D,
  `=`/keypad `+` = front-end `+`, `-`/keypad `-`/`4`/`Esc` = front-end `−`, `W A S D` = directions.
- **Game controllers** through GameController (Switch Pro Controller, Joy-Cons, Xbox/DualSense, MFi):
  d-pad or left stick, A/B/X/Y → A/B/C/D, Menu → `+`, Options → `−`, L1/R1 → coin/start.
- `KOF98_SCRIPT=<file>`: drive player 1 from an input script **inside the presenter's frame loop**
  (the same text format `run --input` reads). The CLI advances cycles differently, so this is what
  makes headless checks of the *app* honest.
- `KOF98_SHOT_AT=<seconds>`: move the `KOF98_SHOT` capture later, to look at boot stages one by one.
- CLI `run` prints an `irq state:` line (display control, pending lines, palette bank).

### Known gaps
- **Sound: the M1 driver is alive but never programmes an instrument.** The path is now fully mapped: the
  Z80 runs the cartridge M1 (not the BIOS sm1), the OPN-B timers latch, `DD/FD`-prefixed register opcodes
  execute, and the NMI command handler at `$0066` dispatches by compare (`CP $03 → $0DC9`, `CP $01 → $0DBB`),
  which restart execution at `$0FFE` / `$0E20`. `$FD25` is only a cache of received command bytes, not a
  jump table.

  `$0E20` is the driver's init: it clears state, writes a batch of YM registers through `$26AE` (port A:
  `$04` address / `$05` data) and `$26C9` (port B: `$06`/`$07`), replies 1, then writes the bytes `$C3` at
  `$FFFD` and jumps there — it **parks in an infinite `JP $FFFD`** on purpose. So the 148 FM register
  writes measured in a whole run *are* that init; everything afterwards must happen in interrupts (YM timer
  at `$0038`, command NMI at `$0066`).

  Measured state on a 900-frame coin + start run: `$0066`, `$0E20` and `$0FFE` all reached; ADPCM-A/B get
  61/67 key-ons; but ADPCM-A `$08-$0D` (level/pan) and ADPCM-B `$11`/`$1B` are never written, and pan 0 is
  silent in ymfm too — so the mix stays at peak 0. The remaining gap is timer-IRQ servicing or the
  sequencer reached from `$0038`, not the command path.
- KOF '98: the attract sequence renders (title, `INSERT COIN`, the demo's `TIME 20` HUD), then the
  picture goes fully black and stays. Ruled out: sprite decode, scroll registers, IRQ2 (the game
  never enables it: `display_control=0x0000`), an empty palette half (`palette_bank=0`,
  3454 entries set), and a stopped board. In that frame the game has moved **every** sprite off
  screen (`x-ctl` all `0xbe00`, `y-ctl` all 0), i.e. it stops submitting sprites.
- Sound: the cartridge driver never reaches its sequencer; FM is functional, not sample-exact
  (`docs/AUDIO.md`).
- No frame-by-frame comparison against MAME yet.

### Cartridges and apps

The two repositories this project merges were 95% the same code, so entries that were duplicated are
recorded once here (board-level items above, cartridge/app-level items below).

- **Every cartridge is a table row.** `crates/neogeo/src/roms.rs`'s `Game` enum holds each cartridge's
  file names and sizes; `games/kof98` and `games/kof97` are a manifest plus a 20-line `main.rs`. KOF '97's
  spec: 5 MiB program, 128 KiB M1, 12 MiB samples, 40 MiB sprites, `232-*` names, ACA gzip repack.
- **One presenter for every cartridge.** `app/macos/build.sh kof98|kof97` picks the bundle identifier,
  which decides the preferred cartridge and the per-app support folder (config, log, default ROMs).
- **Real key presses reach the game.** `addLocalMonitorForEventsMatchingMask:` returns an object that is
  removed when deallocated; the result was discarded, so under ARC the monitor went away and only the
  synthetic `KOF98_KEYTEST` path worked (`2`/`3`/`4` and `U`/`I`/`O`/`P` did nothing). The monitor is held
  now. Mapping re-verified: 32/34/31/35 → `0xFFEF/0xFFDF/0xFFBF/0xFF7F` (A/B/C/D), 19/20/21 →
  coin / start / minus.
- **An old `config.json` no longer overrides the default keys.** The file is versioned (`"version": 2`);
  older files are ignored and rewritten.
- **Controls**: `U I O P` = A/B/C/D, `2` = coin, `3` = start, `8` = A+B+C, `9` = A+B+C+D,
  `=`/keypad `+` = front-end `+`, `-`/keypad `-`/`4`/`Esc` = front-end `−`, `W A S D` = directions,
  `1` = the info panel. Game controllers through GameController (Switch Pro, Joy-Cons, Xbox, DualSense,
  MFi).
- **`1` info panel** (semi-transparent overlay: FPS, size, filter, speed, frames, hotkey list).
  `KOF98_HUD=1` starts it visible; `KOF98_SHOT_UI=<png>` renders the view tree (panel included) to a PNG.
- **Input scripts can press `plus` / `minus`**, so a headless run can confirm a mode like the app's `=`
  key (port bits 10/11, the same bits the presenter sends).
- **The picture no longer sits flush with the window edge** (2% inset, so the bottom HUD row is not
  clipped by the frame).
- **The game runs at the arcade's 59.19 Hz**, not at the display's refresh rate (120 Hz panels ran it at
  2x).

### Verified with a BIOS

- KOF '98: BIOS self-test → attract screens (`INSERT COIN`, the demo's `TIME 20` HUD).
- KOF '97: BIOS self-test → `NEO-GEO / MAX 330 MEGA` → `SCORE RANKING`, then coin + start reaches
  `MODE SELECT` / character select. Pictures in `docs/kof97-*.png`.

## [0.1.0] — first public cut

Tagged `v0.1.0`. **You need your own cartridge ROM and your own system ROM (BIOS):** this repository ships
neither, and it never will.

- One board, many cartridges: `crates/neogeo` is the MVS hardware; `games/kof98` and `games/kof97` are a
  manifest plus a 20-line `main.rs`. Cartridges are now a data table (`CARTRIDGES`), so adding a game is
  one row.
- `cargo build --release --offline` builds all three binaries; `cargo test` passes 91 board tests.
- macOS app: `app/macos/build.sh kof98|kof97`.
- BIOS boots fully; KOF '98 renders its attract screens, KOF '97 reaches MODE SELECT / character select.
- Audio produces sound (peak 5,120 on a coin + start run) but **not continuous BGM yet** — see
  `docs/AUDIO-FIXES.md` for how far the sound board got and what is still open.


- First cut: MVS board model (68000, LSPC, Z80 + YM2610), four 4K filters in linear light,
  CPU/GPU cross-checked, macOS / iOS / Windows presenters, 24–28 self-test gates.
