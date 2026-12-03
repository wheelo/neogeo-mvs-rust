# Audio: the ten bugs between "silent" and "pok, pok, pok"

This is the record of making the MVS sound board actually audible. Every entry names the evidence that
found it — a counter, an address, or a line of the reference implementation. It is written down because
none of these are guessable from the code alone, and the same ten failures will be waiting in the next
cartridge.

The reference used throughout is the KOF '97 static recompilation vendored at
`repo_backup/The-King-of-Fighters-97-Recomp` (its `neogeorecomp/src/audio.c` + `ym2610.cpp`, and the ymfm
sources under `ext/ymfm`). Where this crate disagreed with it, the reference won.

## 1. The app could not play audio at all

The macOS presenter built one 1-second `AVAudioPCMBuffer` of **int16 interleaved** PCM and looped it
through an `AVAudioPlayerNode`. That combination is silent, and even when it works it is a canned
self-test, never the game.

Fixed: an `AVAudioSourceNode` with a 48 kHz stereo **float32** ring buffer; the presenter pushes one
board frame's worth (811 samples) per board tick, and the self-test tone loops only while the board is
idle. Verified: `audio out 48000 Hz, 2 ch, engine running=1`, `audio first slice: self-test, rms 29.8`.

## 2. The Z80 ran the BIOS `sm1`, not the cartridge `M1`

MAME's `init_audio()` gives the audio bank two entries (0 = `sm1`, 1 = the cartridge's `M1`) and selects
**entry 1**: with a cartridge inserted, the Z80 runs the cartridge's own driver.

Ours set `use_bios_sound = !sm1.is_empty()` and never switched. The 68k's commands (values 1/3/7) landed
in a driver that does not understand them — it only ever reached its own "stop" handler — so nothing was
ever programmed.

Evidence: `visited` probes showed `cmd2-stop=true`, `cmd3-play=false`, and the report printed
`z80 rom: sm1 ... use_bios_sound=true` after a whole run.
After: `ADPCM-A key-ons 0 → 61`, `ADPCM-B key-ons 0 → 67`.

## 3. `DD`/`FD` before an opcode they do not affect

`DD 50` is `LD D,B` and `FD 32` is `LD (nn),A` on hardware; the prefix only changes the opcodes that
mention `HL`/`H`/`L`/`(HL)`. The index-prefix handler rejected them as unimplemented, which stopped the
driver at `$591F` and, once fixed there, again at `$00D1`.

Fixed by rewinding one byte and re-executing through the main table. After: `last_error: None`,
69 million fetches, no stop.

The two tests that used `DD FF` as "an unknown opcode" were wrong (that is `RST 38h`); they now pin the
hardware behaviour instead.

## 4. The OPN-B timer period registers were the FM DT/MULT registers

The periods live in `$24` (timer A high 8 bits), `$25` (timer A low 2 bits) and `$26` (timer B). The
model used `$30`/`$31`, which are FM `DT`/`MULT`, so the period never moved off its default and the
driver's own programming was discarded.

Evidence: `$27` writes reported `A period 4096 B period 16384` forever; a real driver-programmed value is
**4092**.

## 5. The timer load bit re-armed on every status poll

The KOF drivers write `$27 = $1f` on *every* status poll (load A+B, enable A+B, reset A). Re-arming the
expiry on each write postponed it forever: two writes are ~1,800 Z80 clocks apart, the period is 4,092,
so the flag never latched and the Z80 spun ~300,000 status reads without keying a channel.

Fixed: a load bit arms the timer only when it is not already running. After: status alternates
`0x81 / 0x82 / 0x00` and the interrupt fires.

## 6. `IN r,(C)` left `port_high` stale

The MVS bank-select ports need the *high* address byte: **A** for `IN A,(n)`, **B** for `IN r,(C)`. Only
the first form set `port_high` here, so a bank read through `IN r,(C)` reused the previous value and the
driver selected the wrong bank — the same failure class as the reference's "M1 bank-mask" bug.

Fixed in the `ED 0x40..0x78` handler.

## 7. The M1 bank mask (checked, and an experiment reverted)

The reference's repair note says its runtime added `0x10000` to every M1 bank offset, so the driver read
`0x18000`-`0x1F000` instead of `0x08000`-`0x0F000`. Its *working* reader is:

```c
uint32_t reg_mask = size ? (((uint32_t)size - 1u) & 0x3FFFFu) : 0;
off = (s_bank[window] & reg_mask) + (a & win_mask[window]);
```

No base offset. Ours already matched; an experiment that added `0x10000` was reverted, and `rom_offset`
carries the reference's formula with a comment so nobody re-adds it.

## 8. The Z80 clock drifted away from the 68k clock

`Sound::run` derived its target from `z80.cycles + budget.max(1)` per call. Callers hand in a few cycles
per instruction, so `max(1)` inflated the Z80 clock over millions of calls: the YM fired **74,299** timer
interrupts in 900 frames where the programmed period implies ~14,900.

Fixed by accumulating 68k cycles (`z80_clock_accum / 3`). After: **29,358** IRQs — about 2× the
single-timer figure, i.e. both timers firing as programmed.

## 9. The timer re-armed at `cycles + period`

A late tick dragged the schedule forward, and a burst of ticks at the same cycle inflated it. Now
`due = due + period`.

## 10. The ADPCM EOS flag was never reported — this was the gate

This is the one that kept the whole board silent.

The driver parks itself in `JP $FFFD` after init (verified by disassembling `$0E20`) and does **all** its
work from interrupts: the command NMI at `$0066` and the YM timer at `$0038`. Its music advances by
starting an ADPCM segment and **polling for EOS** before starting the next one.

ymfm's semantics, from `ymfm_opn.cpp`:

```c
uint8_t ym2610::read_status_hi() { return m_eos_status & m_flag_mask; }   // port read offset 2
// EOS lives in bit 7, mirrored into bit 6
uint8_t live_eos = (adpcm_b.status() & STATUS_EOS) ? 0x40 : 0x00;
m_eos_status = (m_eos_status & ~0xc0) | live_eos | (live_eos << 1);
// $1C write: mask and clear
m_flag_mask = ~data & 0xBF;
m_eos_status &= ~(data & 0xBF);
```

We never reported EOS, so "that segment finished" never arrived. Measured before the fix, in one
900-frame run:

| counter | value |
|---|---|
| writes to `$1C` (EOS reset) | 56,575 |
| writes to `$10` (ADPCM-B control) | 28,286 |
| ADPCM-A level/pan `$08-$0D` | never written |
| ADPCM-B pan `$11` / level `$1B` | never written |
| FM register writes | 148 (all of them `$0E20`'s init) |
| audio | **peak 0** |

Fixed by raising EOS when ADPCM-B reaches the end without repeat, masking/clearing it on `$1C`, and
returning `eos_status & flag_mask` from status-port reads. After, in the same run:

| counter | before | after |
|---|---|---|
| `$1C` writes | 56,575 | **740** |
| `$10` writes | 28,286 | **377** |
| audio | peak 0 | **peak 5,120, rms 305.2** |

The driver stopped spinning and started programming the chip.

## 11. Sample generation was quantised to the frame boundary

The reference generates samples **up to the Z80 clock before every register write**
(`generate_to_now()`), so each write lands on the right sample and the frame loop takes them at the end.

Ours rendered a whole frame of audio once, at the frame end — every write of that frame landed on the
same sample, a 16.7 ms quantisation. That is exactly the sort of jitter a driver that polls EOS cannot
tolerate.

Fixed in the presenter path: `Kof98::tick` renders in ~0.33 ms chunks (4,000 68k cycles at 250 cycles per
48 kHz sample) while the CPU loop runs, and `kof98_audio_render` copies the accumulated buffer.

## 12. `Sound::run` capped itself at 64 instructions

The loop bound was a hang guard, but it also truncated a large catch-up — the frame remainder handed to
the sound board when the 68000 stalls (a `STOP`/wait breaks the tick loop). Raised to 4,000: still a
guard, no longer a silent shortfall.

## What is still open

- The mix is audible but **has not been listened to**; whether a full BGM sequence plays, or only the
  first segments, needs ears on the app.
- FM is programmed only 149 times in a run (the `$0E20` init) — the melody voices of KOF '98 do not seem
  to be driven yet.
- FM bit-exactness against `ymfm` is unmeasured; the FM here is a functional synth (direct sine + dB
  envelope), not the chip's log-sine/exp tables.
- No frame-by-frame audio comparison against MAME.

## How to reproduce any of this

```sh
# numbers, without a window
portable-kof98 audio .roms-local --bios .roms-local/bios --frames 900 \
    --input /tmp/coin.txt --wav /tmp/out.wav     # prints counters + peak/rms/non-zero

# what the driver is doing
KOF98_YM_TRACE=1    # per-register writes that matter ($1C, $10, ADPCM level/pan, $27)
KOF98_SND_TRACE=1   # Z80 command/vector entries

# the app
KOF98_KEYLOG=1 KOF98_KEYTEST="19:10:300,20:12:300" open dist/macos/kof98-rust.app
# → "audio board peak N at T s" every ~2 s
```
