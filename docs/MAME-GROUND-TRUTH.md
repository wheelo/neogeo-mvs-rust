# MAME as ground truth (built locally)

This file records how a local MAME was built from `games/mame` and what it proved about
our emulator's remaining "can't enter a match" problem. Everything here is measured, not
guessed.

## Build (macOS)

`games/mame` is a MAME **0.289** sparse/partial clone. It was expanded to the full source
(`git sparse-checkout disable`, ~1.2G) and the driver list was cut to NeoGeo only
(`src/mame/mame.lst` = the `snk/neogeo.cpp` block; 289 drivers) so only that driver compiles.

SDL2 was not installed, so the build uses the **native macOS OSD** (no SDL):

```sh
cd games/mame
make -j14 OSD=mac          # -> ./mame (NeoGeo-only, 289 drivers)
```

Run headless:

```sh
./mame kof98 -rompath ../romsets -video none -sound none -seconds_to_run 40 \
    -nothrottle -skip_gameinfo -autoboot_script <script.lua> -autoboot_delay 0
```

Only **one** `-autoboot_script` is honoured, so input injection and memory dumping must be
in the same Lua file. Note `-verifyroms` reports the set "bad" only because the optional
uni-bios variants are absent — the required BIOS (`sp-s2.sp1` etc.) and all KOF '98 ROMs are
present and it runs.

## Authoritative `$380000` (SYSTEM port), from `src/mame/snk/neogeo.cpp`

16-bit port; the byte read at the even address `$380000` is the high byte:

| bits | meaning |
|---|---|
| 8-11 (byte 0-3) | P1/P2 start & select (`startsel_edge_joy_r`) |
| **12-14 (byte 4-6)** | **memory-card status** — `get_memcard_status()` = `0x07` when no card, `0` when present |
| 15 (byte 7) | MVS (`1`) / AES (`0`) |

P1 controller is the **high byte** of the word at `$300000` (`in0_edge_joy_r` =
`((P1) << 8) | DSW`). `Mvs::status_b` already returns `0xFF` here — **identical to MAME**
(no card). So `$380000` is not the problem.

## What MAME proved

With dense input (coin, then `start`/`A`/`right` every few frames), **MAME enters a match**:

```
[pc] f=1400 PC=00a144 inmatch=00 charset=0e0100
[pc] f=1600 PC=00a144 inmatch=18 charset=0e0100   <- in a match
[pc] f=1750 PC=00a148 inmatch=1a charset=0e0100
```

Note `inmatch` is `$10A786`; it goes nonzero, and during the match MAME's PC sits in the main
loop's vblank wait (`$a144`). Crucially **MAME reaches a match with `$10A796 == 0`**.

Our emulator, same input, does **not**: it re-runs the character-select code every frame
(PC page `$029300` ~97% of steps), `chars` stays `00/00/03`, and `$10A796` is also `0`. So it
is **stuck in character-select and never completes the pick**, while MAME completes it.

The pick loop at `$0293c2`:

```
$293c2: MOVE.L (A5+$2796),D1   ; D1 = $10A796
$293c6: BTST   D0,D1
$293c8: BEQ.S  $293d6          ; clear bit -> proceed
$293ca: ADDQ.W #1,D0
$293cc: CMPI.W #8,D0
$293d0: BLT.S  $293c6
$293d2: MOVEQ  #0,D0
$293d4: BRA.S  $293c6          ; spins only if low 8 bits are all set (0xFF)
```

`$10A796 == 0` rules that loop out, so the exact hot loop in page `$0293` is still to be
pinned (needs a 16-byte-granularity PC histogram at the stall frame). The divergence is a
**code-flow / char-select completion** difference, not rendering, audio, media, `$380000`, or
the P1 input byte (all verified equal to MAME).

## Next step

Instrument 16-byte PC buckets at the stall frame to get the exact spinning instruction, dump
the bytes it waits on, and compare with MAME's same-phase state — then fix and re-test toward
the match + BGM.
