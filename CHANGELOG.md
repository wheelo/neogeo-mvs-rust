# Changelog

Dates are the day the change landed in this tree. This project ships **no game data**, ever.

## [0.2.0] - 2026-12-08

Second public cut. The match is no longer silent (the Z80's banked `$8000-$FFFF` windows returned
offset 0), FM and SSG are bit-exact against `ymfm`, and the vendored engine carries the ADPCM key-on
traces plus the re-measured ADPCM-A wave from `portable-kof98`.

### Fixed
- **The match is no longer silent: every `$8000-$FFFF` ROM window read returned offset 0.**
  `Sound::port_in` computed the bank from `self.z80.port_high`, but `run` moves the executing Z80 into a
  local (`mem::replace`) so the bus callbacks can borrow the board — `self.z80` during `step` is a fresh
  dummy with `port_high == 0`. The bank value is the high byte of the port *address* (already in the
  `port` argument), so the select now uses `port >> 8`. With the windows broken, the song pointer tables
  in banked ROM decoded to code addresses, the music interpreter walked code as a script, hit an
  out-of-range opcode and wedged in a frame-eating delay loop (`$1D72`/`$1DB0`), starving the command
  queue — which is why the match and the post-round song were silent.
- The YM timer status read saw `self.z80.cycles == 0` for the same reason; it now uses `self.step_clock`.
  `docs/AUDIO-EVENTS.md` §19.

### Added
- Regression test `a_bank_select_executed_by_the_running_driver_takes_effect`: a tiny M1 selects bank 1
  with `IN A,($08)` and reads `$F000`; it fails on the old code and passes on the new.
- `scripts/mame-audio-compare.lua` (inject the game's input curve into a local MAME and record its mixer)
  and `scripts/audio-envelope-compare.py` (RMS-envelope comparison).
- `scripts/ymfm_ref.cpp` — a harness built against MAME's vendored `ymfm` that dumps the YM2610's raw FM
  output for a `w/g` register sequence (the sample-level oracle).
- **The FM operator core is now bit-exact against `ymfm`.** Ported the 256-entry 4.8 log-sine waveform,
  log-domain `compute_volume`, integer `compute_phase_step`, exact `cache_operator`/`clock_envelope`,
  the `s_algorithm_ops` routing table with operator-1 feedback, and the `rshift=1` output. Verified
  with `scripts/ymfm_ref.cpp` (MAME's vendored ymfm) vs this engine: single and multi-channel sequences
  match **sample-for-sample (100 %, max abs diff 0)**. `docs/AUDIO-FIXES.md`.
- **Fixed a real FM pitch bug:** ymfm packs `block_freq = (($A4 & 0x3f) << 8) | $A0`, so `fnum` is 11
  bits and `block` is `$A4` bits 3-5 (not the datasheet's 2-4 / 0-1); we were putting notes 1-2 octaves
  high.

### Added
- **SSG is now bit-exact against `ymfm`.** Ported `ymfm_ssg.cpp` + `ssg_resampler::resample_2_9`: the
  three tone counters, the 17-bit noise LFSR, the envelope generator with its shapes, the 32-entry
  `s_amplitudes` table, and the exact 2:9 resampler (9 clocks per 2 output samples, `(s0+s1+s2)*2/27`).
  Verified with `scripts/ymfm_ref.cpp` (now dumps `data[2]`) vs `ssg_trace`: two tone/noise/envelope
  sequences match **sample-for-sample (100 %, max abs diff 0)**. `docs/AUDIO-FIXES.md`.
- Known gaps: LFO (PM/AM) unmodelled; ADPCM gain / register timing not bit-exact.
- **Vendored engine synced with `portable-kof98`:** the YM2610 now has two opt-in key-on traces,
  `KOF98_A_TRACE=1` and `KOF98_B_TRACE=1`, which print each ADPCM-A/B key-on with the V-ROM window it
  will play (channel, `start`/`end`, level, pan, chip tick). Silent unless set, like `KOF98_YM_TRACE`.
  `docs/AUDIO-RADAR.md` §6-7.

### Findings (the ADPCM-A key-on wave, re-measured)
- The 270 ADPCM-A key-ons in the reference 2600-frame run are all well formed: `start < end` every time
  (1,536 … 34,560 bytes), non-zero level, pan 1-3 (never the silent 0), and no channel keyed twice in
  one tick. The "32 key-ons where MAME keys 0" figure in `docs/AUDIO-RADAR.md` §3 does not reproduce
  and is now marked historical there; the MAME side is still unmeasured on this machine, so this is
  "well formed", not "matches MAME". `docs/AUDIO-RADAR.md` §7.

### Findings (single keyed FM channel, before the port)
- Both chips produced the same peak (16336) but essentially uncorrelated waveforms (**r ≈ 0.01**) — the
  gap was the synthesis. This is what the bit-exact port above closed (100 % identical now).
  (The `ym2610` constructor masks channels `0x36` by default; the harness passes `0x3f`.)

### Findings (MAME 0.289 audio comparison)
- Both emulators play audio continuously from a few seconds in and enter the match at ~frame 2040
  (`$10A786` = `$18`), independent of button-hold length; the silent match was ours and is fixed. The
  envelopes correlate at **r ≈ 0.43 at zero lag** — same shape, our mix quieter early and louder around
  66-87 s. Remaining gap is the synth (FM not ymfm bit-exact), not the data. `docs/AUDIO-FIXES.md`.

### Fixed (diagnostics)
- The `audio` summary printed `act5@$06CD` and `act4@$0AC0` — exactly backwards. `$06CD` is action 4
  (the ADPCM-B segment start), `$0AC0` is action 5 (the song loader). Labels are now
  `act4(adpcm-b)@$06CD` / `act5(loader)@$0AC0`.

### Findings (command table)
- KOF '98's `$3038` action table holds only actions 0/2/5 (no 1/3/4), so action 4 — the ADPCM-B
  streaming-segment path (`$06CD` → `$0700`, fills `$FA1D`) — is unreachable. `$FA1D` staying 0 is
  correct; the BGM is FM, drums are ADPCM-A, and the single ADPCM-B channel is unused by this
  cartridge. `docs/AUDIO-EVENTS.md` §20.

### Findings (a 101-second run, after the fix)
- With real ROMs the 101-second run now has audio **throughout** (before: only seconds 7-24). At 2,000
  frames the loader `start` counter goes 1 → 9 and note-on/note-off 34/7897 → 214/177; frame 1500's Z80
  PC histogram returns to the main loop (`$0130/$0120/$0140`) instead of `$1db0`.

### Earlier findings (a 101-second run, before the fix)
- **Timeline**: re-entries at 224/402; song `$7F` starts at 1166 and is killed by the re-entry at 1201;
  song `$0071` requested 1421-1721 (the audible music); SFX every 30 frames from 2145; a live match
  2500-5000 (timer 53 → 03); at **5184** the round ends and `$0065` (a song) is enqueued.
- **The match is silent**: audio exists only in seconds 7-24 of the WAV; from 24 s on the mix is exactly
  zero, including the SFX the queue delivers. The queue does drain (wi == ri at 5180/5400/5599), so
  `$0065` reached the Z80, but the loader start counter stays 1 and `$FD19` ends at `$18`.
- **Next**: what the driver needs after a `$03` re-entry — `$0FFE` → `JP $0000` → `$00B0` clears
  `$F800..$FDDD`; a before/after RAM diff shows the initialisation still missing.
  `docs/AUDIO-EVENTS.md` §18.

### Added
- The sound-queue probes cover the whole 128-byte ring (`$10D938-$10D9CF`) and print the enqueuing
  routine's return address.

### Findings
- **Driver re-entries are not periodic**: `$0301` at frames 224, 402, 1153 and 1201 (boot/coin/start and
  once after start). Each wipes the driver (`$0FFE` → `JP $0000` → the `$F800..$FDDD` `LDIR`), which is
  what kills the song started at frame 1166.
- **The song is requested before the match**: `$0071` at frames 1421/1451/1481/1511/1690/1691/1709/1721
  (the attract/how-to-play music, audible).
- **During the match only SFX are queued**: `$1a1e` / `$1dae` every 30 frames from 2145 to 2385. The
  missing match BGM is the game not asking for it; the audio path is complete.
  `docs/AUDIO-EVENTS.md` §17.

### Added
- `KOF98_CMD_TRACE` also logs the sound queue: `[queue]` for the index writes and `[queue16]` for the
  16-bit entries at `$10D940`.

### Findings (corrects §13)
- **The queue is a ring of words, not bytes** (write index `$10D938`, read index `$10D939`, entries at
  `$10D940`). The writer stores a word, the drain `$7A46` sends it a byte at a time and **drops
  `$00`/`$01`** — which is why the wire looked like `$1A/$1E/$1D/$AE`.
- A work-RAM dump at frame 2,399 shows `$0003 $0101 $0101 $0007 $0020 $0022 **$007F** $0301 …`: the game
  **does** ask for the song (`$7F` → the loader, which starts it five times), alongside `$0003`, a driver
  **re-entry**.
- The re-entry is what kills the music: the M1's reset path runs `LD BC,$05DD / LDIR` over its own state
  and zeroes `$FD0A`. The song starts, the next `$03` wipes it. Next question: why the 68k re-enters
  every ~30 frames (it reads the reply about 860,000 times, so the handshake is where to look).
  `docs/AUDIO-EVENTS.md` §16.

### Changed
- **The FM envelope is ymfm's exponential EG, ported from `games/mame/3rdparty/ymfm`.**
  `attenuation_to_volume` (256-entry power table) and `attenuation_increment` (64-entry) are generated by
  extraction from the source; `effective_rate`, the 5-bit `keycode`, the four `eg_rate`s, `eg_sustain`,
  `clock_envelope` and the `EG_CLOCK_DIVIDER = 3` counter are line-by-line ports. Operators output
  through `attenuation_to_volume(env << 2)` (14-bit) and the FM mix shifts `>> 1` instead of `>> 3`;
  `SL` and `KSR` are honoured and rates are cached on key-on.
- A note now reads `11183 → 9318 → 8674 → … → 1700` over ~200 ms (converging on `SL = 3`) instead of a
  linear ramp: FM peak 3,844 → **11,190**, live FM samples 43k → **313k**.

### Fixed (while porting)
- ymfm's attack step is `env += (~env * increment) >> 4` with a 16-bit `env`, so `~env` is `-(env + 1)`
  and the attenuation *decreases*; reading it as `0x3ff - env` makes the note fade out during attack.

### Known gap
- **No BGM.** A match only queues SFX ids (`$1A/$1E/$1D/$AE`), never a song id — a 68k game-state
  question. `docs/AUDIO-EVENTS.md` §15.

### Fixed
- **`ED A3` is `OUTI`, not `CPD` — this is why the "radar" tone had no instrument.** `INI/OUTI/IND/OUTD`
  did not exist and `LDD`/`CPD` sat on the wrong opcodes (`ED A2`=`LDD`, `ED A3`=`CPD`, `ED A8`=`LDI`,
  `ED B2/B3`=`LDDR/CPDR`). KOF '98's M1 uploads an FM instrument with `OUTI` (`$14ED`), so every
  operator kept `AR/DR/SR/RR/MULT = 0` and the chip produced a bare sine — the sustained ~198 Hz drone.
  Added `block_io` (with `INIR`/`OTIR`/`INDR`/`OTDR`) and put `LDD/CPD/LDDR/CPDR` on `ED A8/A9/B8/B9`.
  Measured: `$04`/`$05` went from 156,013/36,539 (4.3:1, 119,474 orphan latches) to 43,414/43,365
  (1:1, 49); the FM census gained the full operator set; a key-on shows a real instrument
  (`ar=[26,24,20,20] dr=[8,3,7,16]`); the FM solo went from 4 long bursts at 198 Hz to 16 short bursts
  at 202/66/70/604/806 Hz. Pinned by `ed_opcodes_decode_as_ini_outi_ind_outd_not_ldd_cpd`.

### Added
- `KOF98_YM_PORTS[=_FROM]` (YM port writes with pc and frame), plus port counts and an orphan-latch
  counter under `KOF98_FM_REGS`.

### Known gap
- The FM envelope is linear where ymfm is exponential, so notes are shorter and quieter than on the
  chip. `docs/AUDIO-EVENTS.md` §14.

### Added
- `KOF98_CMD_TRACE` now prints the 68k **caller** (return address read off the emulated stack); `Bus`
  gained a no-op `set_cpu_sp` so the board can report the 68000's SP for that probe.

### Findings
- **`$7A46` is a ring buffer of command bytes** (write index `$10D938`, read index `$10D939`, queue at
  `$10D940`), sending one byte per frame from the main loop and skipping `$00`/`$01`; `$7A66` is the only
  `MOVE.B Dn,$00320000` in the cartridge.
- **During a match the game asks for sound effects only**: `$1A`, `$1E`, `$1D`, `$AE` every ~30 frames,
  where `$1A/$1D/$1E` are SFX handlers (`$0EAA`/`$0EF2`/`$0ED4`) and `$AE` is dropped
  (`$3038[$8E] = 0`). No song id is queued after the coin, which is why there are hits and no BGM.
- BGM is therefore a game-state question, not an audio one. `docs/AUDIO-EVENTS.md` §13.

### Changed
- **PC keyboard: `4` opens Settings, `5` closes it** (was: `4` was an alias of the front-end `−`).
  `U I O P` = light punch / light kick / heavy punch / heavy kick, `2`/`3` = coin/start, `=`/`-` (and
  keypad `+`/`-`, `Esc`) remain the front-end pair. `4`/`5` are front-end keys and never reach the pad
  word (verified with `KOF98_KEYLOG`). Documented in the README and the `1` panel.

### Fixed
- **Opening Settings crashed with `EXC_BREAKPOINT` (`__CF_IS_OBJC`).** `-[KofSettings nameFor:]` handed
  `TISGetInputSourceProperty(..., kTISPropertyUnicodeKeyLayoutData)` to `CFDataGetBytePtr` without a type
  check — the property is not always a `CFData` — and then released it, though the caller does not own
  it. Now type-checked (`CFGetTypeID(prop) == CFDataGetTypeID()`), with `CFRelease` only on the copied
  `TISInputSourceRef`.

### Added
- `KOF98_CMD_TRACE=1` logs every 68k `$320000` write with the sending pc and frame (first 400), and
  `KOF98_SND_EVENTS` logs every write to `$FD0A`/`$FD0B`/`$FD12` with frame and pc (`[song]`).

### Findings (2,400 frames, coin + start + A)
- **The `$3038` action table, complete**: `$20..$56` → 2 (`$01A4`), **`$65`/`$70..$73`/`$7A`/`$7F` → 5
  (song loader `$0AC0`)**, `$C0..$FF` → 3 (`$01D3`), everything else ignored.
- **Songs start and are then wiped.** `$FD0A` is set at frames 1166/1455/1503/1512 (`pc=$0B0A`) and
  cleared by an **`LDIR` at `pc=$00C2`** (the reset path copies 1,501 bytes over its own state) at
  frames 224/401/403/1152/1154/1202, and by the stop-all at `pc=$10D2` at frame 1642.
- **The cartridge resets the driver on coin and on START**: `$00087C` is
  `MOVE.B #$01,$00320000`. That kills the song started at frame 1166.
- **After the match starts the loader is never asked again**: the 68k stream is `$1A`/`$1E`/`$1D`
  (→ `$0D6B`) plus `$AE`, whose table entry is 0, so the driver drops it. That group (which looks like
  a 16-bit payload, `$1E1A`/`$AE1D`) is the remaining question. `docs/AUDIO-EVENTS.md` §12.

### Added
- The `audio` summary now prints the M1 song loader's exits (`no_entry`/`busy`/`start`/`stop_all`) with
  `$FD0A`/`$FD0B`/`$FD12`/`$FD19`, and `KOF98_SND_EVENTS` echoes the first 200 opcode fetches with their
  address (`[op] <op> from $addr`).

### Findings (2,400 frames, coin + start + A) — corrects §8/§10
- **Songs *are* loaded.** The command protocol is `$3038` (ROM) → action: `$0175` maps a command to one
  of five (`1` → `$0D6B`, `2` → `$01A4`, `3` → `$01D3`, `4` → `$06CD` ADPCM-B segment, `5` → `$0AC0`
  song loader). `$20..$4B`/`$50..$56` → 2 and **`$65`, `$70..$73`, `$7A`, `$7F` → 5**; `$7F` is song
  index 31 → `$774B`, a valid header with four channel pointers.
- Measured loader exits: `no_entry 5`, `busy 0`, **`start 5`**, `stop_all 1`. The interpreter fetches
  real song bytes (`$7B57`, `$7D3E`, `$7DD9`, `$7E78`; opcodes `$26/$07/$2C/$08/$31/$03/$2A/$0E`).
- The channel work area is **`$D121`** (four 8-byte entries), not `$F9DB`; the latter is a note-off-only
  structure, which is why its write probe only saw zeroes.
- Remaining: which call clears `$FD0A` (playback ends) and why the note values are 0 (99.75% note-off).
  `docs/AUDIO-EVENTS.md` §11.

### Added
- The `audio` summary now counts the M1 note dispatcher's **note-on path** (`$0391`) and **note-off
  path** (`$03AA`), and histograms the note value at `$0368`.

### Findings (2,400 frames, coin + start + A)
- `$0AB6` is `A + B`, so `$FD17 = C + B`: a channel/base index, not a note.
- `$0368` is the note dispatcher; a **note value of 0 means note off** (`LD A,D; JP Z,$03AA`), and
  `$03A7` writes `$80 | $26FF[channel]` to bank-1 register 0 (bit 7 set = key-off).
- **99.75% of its calls are note-off**: note-on 31, note-off 12,153; the real note entry `$0368` only
  twice (value `$F0`). The two hot opcodes `$39`/`$3B` end at `$1DC7: LD A,C; JP $03A7` — "switch
  channel `$FD17 - 8` off".
- With the §8 finding (the streamer at `$2170` never runs), the chain is complete: no song is loaded,
  so the interpreter consumes bytes that resolve to note-off. The remaining gap is upstream: what should
  set the script pointer used at `$2170`. `docs/AUDIO-EVENTS.md` §10.

### Added
- `KOF98_SND_EVENTS` also logs the **dispatched opcode** (`E OP <clock> <frame> <op>`) at `$1C65`, and
  the `[snd]` state line prints `$FD17` — the command value the note handlers branch on.

### Findings (2,400 frames, coin + start + A)
- **The M1 music engine is alive.** The interpreter at `$1C4F` ticks at ~53 opcodes/s (2,106
  dispatches) and 12 channel scripts reach their `$FF` terminator. `$1C8A` is a 4-byte slot jump area
  (op 3 → `$2050`, op 8 → `$2100`, op 0x0C → `$2170` — the ring writer that never runs, §8); bytes
  `>= $C0` carry an opcode, bytes `< $C0` are parameters for the previous one (`$1C77`).
- **It yields almost no notes:** 52 writes to `$28`, only **16 key-ons** (~0.4/s). The note path works
  (`$28 = $F1`, mask `$0F`), so it is a gate, not a decode.
- **The gate is `$FD17`:** the frequent opcodes (`$39` 1,144×, `$3B` 889×) enter `$1D6C`, which does
  `LD A,($FD17)` then `CP $05`/`CP $08`/`CP $0E` and `JP $10B3` for the short cases. `$FD17` is live
  (`0d`, `0e`, `01`, `02`), written at `$1944` from `$0AB6`'s return; `$FD18` moves through
  `$21`/`$7F`/`$33`/`$71`/`$3C`/`$11`.
- Remaining work: `$0AB6` → `$FD17` → note-branch selection. `docs/AUDIO-EVENTS.md` §9.

### Added
- **Song-chain probes.** The `audio` summary now prints `M1 song chain: streamer@$2170 … entry@$1CBB …
  tick@$012B … dispatch@$0175` and `M1 ADPCM-B chain: seg_hdr@$070C pan@$071B level@$072B eos@$0799
  start_seg@$0745`, so the point where the music chain stalls is one line of output.

### Findings (measured, 2,400 frames to a match)
- The driver runs its sequencer (`$012B`), dispatcher (`$0175`) and reaches the streamer's jump-table
  entry (`$1CBB`/`$1CBA`), but **never executes `$2170`** — the routine that writes a command into the
  16-byte script ring `$FDCB` (`LD ($FDCB[$FDDC&15]),B`). With an empty ring every tick returns 0,
  nothing plays, and `$FA1D` stays 0; the ADPCM-B segment routine is never entered, so `$11` (pan) is
  never written either. `KOF98_ADPCM_B_PAN=C0` adds only 0.6% live samples, so the muted pan is not
  hiding any streamed music.
- `$FD18` is not a 0..15 command id: `$0175` routes any byte `>= $20` to `$017C`, not to the `$0D6B`
  table. `docs/AUDIO-EVENTS.md` §8 has the full map.

### Fixed
- **`RETN` restored a stale interrupt state after an NMI.** The Z80 saves `IFF1` into `IFF2` and clears
  `IFF1` when it takes an NMI; the core cleared `IFF1` without saving it, so `RETN` (`iff1 = iff2`) could
  re-enable the sound driver's maskable interrupts after a command NMI. Pinned by
  `z80::tests::an_nmi_saves_and_retn_restores_the_interrupt_state`.

### Changed
- **The MAME *audio* oracle is retracted.** `-wavwrite` with `-sound none` records a **test tone**, not
  the emulated mixer: every run produced the same continuous ~1.2 kHz sine (peaks ~17k from 4 s), while
  the default audio module makes the same run **silent** (all peaks 0). MAME's register trace agrees:
  no FM writes, SSG volume always 0, ADPCM-A only key-offs, no 68k→Z80 commands in the window.
  Register-level comparisons still stand; `AUDIO-RADAR.md`'s "matches MAME's RMS" is withdrawn.

### Added
- `KOF98_FM_REGS=1` (which FM registers the driver actually wrote, per bank), `KOF98_Z80_IFF_TRACE`
  (every `EI`/`DI` with pc and clock), `KOF98_SND_RESET_ON_SWITCH` (experiment), and key-on traces that
  now include `algorithm`/`feedback` plus the full operator set.

### Known gaps (measured)
- **No song is queued**: over 2,200 frames the FM solo has four bursts (5.2 s of audio in 44 s) and the
  full mix 19 bursts (12.2 s of 55.8 s), with `$FA1D` (a BGM segment playing) still 0. The next step is
  the 68k → M1 song-command chain, not the mixer — pitch, levels and mixing are now measured correct.

### Fixed
- **The SM1→M1 handover was never modelled.** MAME resets with `m_use_cart_audio = 0`, so the Z80 starts
  on the BIOS `sm1`; the system latch bit 5 (`$3A0011`) only **swaps the ROM bank** at `$0000-$7FFF`
  under the running Z80, with no CPU reset. The board ran the cartridge M1 from power-on, so its `$27`
  stream began at the M1's constants (`$30`, `$35`) and never showed the `$3f` only SM1 writes. It now
  starts `$30 → $3f → $2f/$1f`, the same values and order as MAME.

### Added
- **`KOF98_SND_EVENTS=1`**: ordered `IRQ`/`W27`/`W28`/`W100`/`R04` log with the Z80 clock, video frame,
  value and both stack return addresses; `KOF98_LATCH_TRACE=1` for every `$3A0000` write;
  `KOF98_SND_DI_AFTER=<frame>` as the experiment that attributes the extra sample keys to the extra
  interrupts. `docs/AUDIO-EVENTS.md` is the write-up.

### Known gaps (measured)
- Same 20 s, same input: this board takes **4,230** timer IRQs and writes `$27` **4,238** times; MAME
  takes **171** and writes **173**, all before frame 149, then drives the music from the 68000's NMI
  commands. Each of our interrupts runs `$194C`, sees the timer-A flag and calls `$12EF`
  (`$27 = $35`, restart timer A) — self-sustaining. `KOF98_SND_DI_AFTER=200` reproduces MAME's keys
  (FM key-ons 16 → 0, ADPCM-A writes 11,114 → 127).

### Fixed
- **FM pitch was 36x too high — the "radar" sound.** ymfm's operator phase is `m_phase >> 10` with the
  waveform indexed by `phase & 0x3FF`, so one cycle is 2^20 phase units and a note is
  `fnum * 2^(block-1) * multiple / 2^20` cycles per sample (clock and sample rate cancel). The model
  kept a `CLOCK / 2^20 / 4 / FM_RATE` factor, so every note played at 1.1-1.4 kHz instead of 50-350 Hz
  and the melody became a repeating beep. FM solo now measures 390 zero crossings/s (198/52 Hz) where
  it measured 13,241/s (1164-1350 Hz); MAME's same seconds measure 314/86/60 Hz. Pinned by
  `ym2610::tests::fm_pitch_matches_the_opn_formula` (1 kHz register set -> 1045 Hz measured).
- **The FM sine was a 64-step staircase**; it now interpolates between table entries.
- **`KOF98_AUDIO_SOLO=fm|a|b|ssg`** keeps one generator in the mix — that is what attributed the
  remaining brightness to ADPCM-A (9,461 crossings/s) rather than FM (97). `audio` also prints per-source
  levels and the `$28` value histogram.

`docs/AUDIO-RADAR.md` has the full write-up (symptom, method, numbers, and the open divergence: this
driver keys ADPCM-A 32 times where MAME keys it 0).

### Fixed
- **Sound board aligned with the `kof98recomp` reference (`neogeorecomp/src/audio.c`) and `ymfm`.**
  The core modules here are the same code as `portable-kof98`; this brings the audio work over
  (`docs/AUDIO-FIXES.md` section 11 records the semantics):

  - **Timer A/B periods were 18x too short.** ymfm arms `(1024 - value) * 24 * 6` chip clocks (8 MHz)
    and timer B `* 16`; in Z80 clocks that is `(1024-value) * 72` and `(256-value) * 1152`, not `*4`
    and `*64`. The driver was interrupted ~3000x/s and polled `$27` 204,969 times over 68 s (MAME:
    175), so it never ran its sequencer. It now keys FM (`$28 = $F1`, key-on 16) and FM is audible.
  - **`$27`**: load on the rise of bits 0/1, stop when they clear, flags on 4/5, bits 6/7 are
    CSM/multi-frequency; a status bit exists only while that timer's IRQ is enabled.
  - **`$28`**: bits 0-1 channel, bit 2 bank, bits 4-7 operator mask, and channel 4 (upper bank) is now
    mixed instead of stopping at channel 3 — a YM2610 has four FM channels.
  - **ADPCM-A**: per-channel level/pan reset to `$DF` (as ymfm does; KOF '98 only writes `$101 = $3F`),
    both levels treated as attenuations, and ymfm's mul/shift output formula.
  - **Levels**: FM scaled to ymfm's 14-bit operator and per-channel `>>1` (the mix used to clip at
    32,768), ADPCM-B `>>9`, SSG from ymfm's 32-entry amplitude table gated by the `$07` mixer.
  - **NMI** is edge-triggered on (enabled && command pending); `OUT (C),r` publishes B as the high port
    byte so the ROM bank select reads the right value.
  - **`audio` wrote two frames of PCM per board frame** (a leftover extra render doubled the length and
    halved the pitch); one frame now produces 811.13 samples, with a carry for the remainder.
  - **`capi::tick`** uses `FRAME_CYCLES` (202,780) instead of the stale 200,000, so the board no longer
    runs 1.4% slow.

  Measured on a 3300-frame coin+start+A run: FM peak 0 → 10,978 (315k live samples), ADPCM-A peak
  14,600, mix peak 10,752 with no clipping, rms 366 → 1,155, and 7-13 s of the run matches MAME's RMS
  (2.2-3.7k against 3.0-3.8k). Tests 95/95, `selftest` 24/24.
- **`BTST Dn,Dm` was executed as `MOVEP`** (carried over with `cpu.rs`): the group-0 dispatcher keyed
  on bit 8 alone, while MOVEP also needs mode `001`, so KOF '98's pick loop at `$0293C6` never saw its
  bit and the screen stayed black. This tree now reaches the character select and a live match.

### Added
- **`KOF98_REGS_AT` / `KOF98_REGS_AT_PC` (+ `_FROM` / `_HITS`)** and `Mvs::pc_history`: the register
  probe that found the `BTST`/`MOVEP` bug, carried over with `cli.rs`/`bus.rs`.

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
