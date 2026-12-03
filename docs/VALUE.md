# Value, positioning and how it compares

## 1. One line

> **A Neo Geo MVS board model written from scratch in Rust, with a native 320×224 → 4K presentation
> pipeline for Apple platforms; every hardware behaviour can be read in the code and is pinned by a test.**

It is not the game, and not a general-purpose emulator front end: it runs **your own cartridge ROM**, and
it **contains no game data whatsoever**.

## 2. The problems it addresses

| Common situation | What existing tools do | This project |
|---|---|---|
| Play KOF '98 on a Mac or iPhone, with a MAME romset in hand | MAME / RetroArch work, but they are emulator UIs; "4K" means stretch plus a filter, and the code is ~1M lines you cannot change | A native macOS/iOS app with a Metal presenter, 4K/120 Hz, and a board of ~10k lines |
| Run on Apple silicon | Many emulators rely on x86 translation layers or SDL | **Zero dependencies**, `cargo build --offline`, Metal directly |
| Read the code to learn how the MVS works | Large emulators hide the hardware behind abstraction layers | Memory map, instructions, flags, banking and latches live in one file each, with addresses in the comments |
| Check whether the emulation is accurate | Compare by eye | `verify / compare / selftest / bench` plus 24–28 gates; the CPU and GPU paths cross-check each other |
| Run two cartridges | Fork per game | **One board, two cartridge specs** (`portable-kof97` only depends on this repository) |

## 3. Technical selling points (testable, not adjectives)

- **Zero dependencies, offline builds**: `[dependencies]` is empty.
- **Readable precision**: mis-parsing two bytes of `ORI #imm,SR` deadlocks the cartridge; getting `MOVEM`'s
  direction bit wrong writes the return address over the stack. Both are recorded in the README with
  addresses.
- **4K is measured**: `selftest --require-4k120` is a gate; the four filters exist twice (CPU reference and
  Metal shader) with the same algorithm, in linear light, letterboxed 10:7 so characters are not stretched.
- **Two-way verification**: the CPU frame is the truth, the GPU enlarges it, and `compare` diffs the two.
- **Diagnosis first**: `kof98_idle_reason()` means a black window always comes with a sentence in the window
  title and the log, instead of "no picture".

## 4. How it compares

| | MAME | FBNeo / Fightcade | RetroArch + FBNeo | ACA NEOGEO (official) | **This project** |
|---|---|---|---|---|---|
| Goal | preserve everything faithfully | online matches | one unified front end | official re-release | **readable + Apple-native + 4K** |
| Code size | millions of lines | hundreds of thousands | front end + cores | closed | **~10k lines (board)** |
| Apple-native / Metal | no (SDL) | no | no | yes (iOS/NS) | **yes** |
| 4K / 120 Hz | up to the front end | no | filters | fixed output | **yes, and gated** |
| Readability | low (hardware abstractions) | medium | low | none | **high (addresses and tests)** |
| Needs ROMs | yes | yes | yes | bundled | **yes (yours)** |
| Positioning | reference implementation | matchmaking platform | generic front end | commercial release | **teaching / porting / 4K presentation** |

**Where it does not compete**: online play, cheat databases, a full compatibility matrix, a skin ecosystem.
**Where it is stronger**: on Apple platforms it is native (no translation layer, no SDL), and its 4K pipeline
can be measured.

## 5. Why it is worth publishing

1. **A readable hardware text**: the LSPC, banking, watchdog, calendar and sound latches are documented with
   *why the first attempt was wrong*. That is rarer than "it runs".
2. **An auditable 4K reference**: "how a 320×224 arcade picture becomes 4K without ruining pixel art" is code
   plus gates, with CPU and GPU implementations checking each other.
3. **A portability boundary you can copy**: eight C symbols, three presenters (Metal / D3D11 / iOS) on one board.
4. **Anti-black-box**: `idle_reason`, crash logs, `verify`, staged screenshots — failures leave evidence
   instead of a black window.

## 6. Legal and scope

- The repository contains **no** game ROMs, BIOS, keys, saves or trademarked art.
- Run it on cartridges **you own**; the legality of ROMs and BIOS images is your responsibility.
- *The King of Fighters* and *Neo Geo* are trademarks of SNK; this project is not affiliated with SNK or
  HAMSTER.
- License: MIT (see `LICENSE`).
