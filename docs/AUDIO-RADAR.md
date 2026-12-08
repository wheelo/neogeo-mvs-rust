# Why the music sounded like a radar (and why the voices were only faintly there)

A symptom report, the method that turned it into numbers, what each number says, and what is left.

Symptom, as heard: after the timer fixes the board was no longer silent — but the background music
came out as a repeating high beep ("radar"), with a little of the character voices audible under it.

**Short answer: two independent faults, both now located.**

1. **FM was transposed up by 36x.** Every note played between roughly 1.1 and 1.4 kHz instead of
   between 50 and 350 Hz, so the melody collapsed into a narrow, repeating beep. This is the radar.
   Fixed and pinned by a test that measures the pitch.
2. **Everything else you could hear was ADPCM-A**, which is percussion and voices; the character
   voices are exactly the "faint voice in the middle". ADPCM-B (the other voice path on this chip)
   is silent because KOF '98 leaves its pan register at 0, and the SSG carries almost nothing.

---

## 1. Method: measure one generator at a time

A summed WAV cannot say which generator is wrong. The mixer therefore has a diagnostic switch:

```sh
KOF98_AUDIO_SOLO=fm|c|adpcm_a|adpcm_b|ssg  # default: the real mix
```

(`fm` / `a` / `b` / `ssg` are accepted too.) It keeps one source in the output, so the same run can be
recorded four times and measured separately. The measurements below use two cheap metrics that need
no libraries:

* **zero-crossing rate (ZCR)** — crossings per second; for a tone this is about twice the
  fundamental, and it rises with harmonic content, so it is a "brightness + pitch" indicator;
* **dominant frequency** — a Goertzel scan over 50–2000 Hz on an 8192-sample window, which is the
  strongest single tone in that second.

Ground truth is MAME's own output for the same scripted input (`-wavwrite`, `kof98h`, same input
timeline). The comparison numbers below are from that file and from this board.

```sh
# the four solos, 3300 frames, same input script as the MAME run
for s in fm a b ssg; do
  KOF98_AUDIO_SOLO=$s portable-kof98 audio .roms-local --bios .roms-local/bios \
      --frames 3300 --input out/play98.txt --wav /tmp/solo_$s.wav
done
```

## 2. Fault 1 — FM pitch: the phase unit was wrong by a factor of 36

### 2.1 What the chip does

ymfm's operator returns `phase() = m_phase >> 10` and the waveform is indexed with
`phase & (WAVEFORM_LENGTH-1)`, where `WAVEFORM_LENGTH` is `0x400`. So **one cycle of the sine is 2^20
phase units**, and ymfm's per-sample step is

```
phase_step = ((fnum << 1) << block) >> 2        // then
phase_step = (phase_step * multiple) >> 1        // multiple is x0.5 when the register is 0
```

which in cycles per sample is

```
f / sample_rate = fnum * 2^(block-1) * multiple / 2^20
```

The clock and the sample rate cancel: the note depends only on `fnum`, `block` and `multiple`.

### 2.2 What this model did

```rust
let hz    = fnum * 2^(block-1) * CLOCK / 2^20 / 4;   // "Hz"
let step  = hz * multiple / FM_RATE;                 // cycles per sample
```

Substituting `FM_RATE = CLOCK / 144` leaves

```
fnum * 2^(block-1) * multiple * 144 / (4 * 2^20)  =  36 * (correct)
```

**36x too high** — a little over five octaves. Measured consequences:

| measurement | before | after |
|---|---|---|
| FM solo, dominant tone at 8-12 s | 1164, 1350, 1164, 1164 Hz (constant) | 198, 52, 198 Hz |
| FM solo, zero crossings at 8-12 s | 13,241/s (~6.6 kHz) | 390/s (~195 Hz) |
| MAME, same seconds | 314, 86, 60, 90, 87 Hz | — |
| unit test `fm_pitch_matches_the_opn_formula` | (test did not exist) | **1045 Hz measured, 1046 Hz predicted** |

The fix is one line in `Ym2610::op_step`, and the new test renders a known register set and measures
the tone, so this cannot silently come back.

### 2.3 Why it sounded like a radar rather than "high-pitched music"

Every note landed in a narrow band around 1.1-1.4 kHz, and the driver's note length (a few hundred
milliseconds) made that band pulse — the classic "beep ... beep ..." of a sweep display. The melody
was still there in the *relative* changes, but five octaves up it is no longer recognisable as music.

## 3. Fault 2 — what the remaining brightness is: ADPCM-A

After the pitch fix the mix still measured 8,872 zero crossings/s in 13-17 s where MAME measures
2,331. Soloing the generators attributes it:

| window | FM solo | ADPCM-A solo | SSG solo | mix | MAME |
|---|---|---|---|---|---|
| 8-12 s | 390 | 1,746 | 0 | 1,434 | 2,476 |
| 13-17 s | **97** | **9,461** | 0 | 8,872 | 2,331 |
| 22-26 s | 0 | **6,390** | 0 | 6,390 | 2,500 |

So FM is now low and musical (97-390 crossings/s), and *all* the high-frequency content is ADPCM-A.
That is expected in kind — ADPCM-A is the percussion/voice chip — but not in quantity: this board
keys ADPCM-A **32 times** over the run where MAME keys it **0 times** (`$100` writes in MAME are all
`$87/$88/$90/$A0`, i.e. bit 7 set = key **off**). So the driver on this board is still reaching code
MAME's does not, and retriggering samples that MAME leaves alone. That is the next divergence to
chase, not a mixing bug.

ADPCM-B measured peak **0**: KOF '98 never writes `$11` (its pan), and pan 0 is silence on ymfm too.
So the voices that *are* audible are ADPCM-A samples, which is why they are faint and buried.

SSG measured 6,006 peak but only ~2,200 non-zero samples in the whole run: the driver leaves its
volume registers at 0 (`$08-$0A` are written with 0), and the `$07` mixer gate keeps the rest quiet.

## 4. A second, smaller brightness source (fixed anyway)

The FM operator used a 64-entry sine table with a zero-order hold, which adds energy at every
multiple of 64x the note. It now interpolates linearly between entries. This did not change the
window measurements above — the pitch error dominated — but it removes a metallic edge from the
timbre that would have remained after the pitch fix.

## 5. What is still open

1. **Driver divergence (the important one).** This board keys FM 16 times and ADPCM-A 32 times in a
   run where MAME keys FM 0 and ADPCM-A 0 (its music is still audible, so its driver takes a
   different path entirely — most likely the timer/IRQ interplay). Until both agree, "the same song"
   is not guaranteed, only "music in the right register".
2. **FM timbre.** The synth here is a sine table with a dB envelope, not ymfm's log-sine/exp
   attenuation tables, so instruments sound different even at the right pitch. Porting
   `attenuation_to_volume`, `envelope_attenuation` and the feedback/phase loop would close it; the
   crate has no dependencies by design (`cargo build --offline`), so it has to be a port, not a link.
3. **ADPCM-A/B rate.** `delta_n` (ADPCM-B) is still ignored and ADPCM-A runs at the fixed 13.9 kHz
   nibble rate. For percussion that is close enough; for long ADPCM-B segments it would be wrong.
4. **A per-register A/B against MAME** was not possible on this machine: MAME's Lua write taps
   segfault (crash reports are in `~/Library/Logs/DiagnosticReports`), so the reference behaviour
   above comes from `neogeorecomp/src/audio.c`, `ymfm`, and this board's own counters.

## 6. Reproduce in one command each

```sh
# pitch regression (must print ~1045 Hz and pass)
cargo test --release --offline fm_pitch -- --nocapture

# what the driver is doing
KOF98_YM_TRACE=1 portable-kof98 audio .roms-local --bios .roms-local/bios \
    --frames 2600 --input out/play98.txt --wav /tmp/x.wav 2>&1 | grep 'key-on ch'

# per-generator levels, in the normal summary line
portable-kof98 audio ... | grep 'ym2610 levels'

# every ADPCM-A / ADPCM-B key-on, with the sample window it will play
KOF98_A_TRACE=1 portable-kof98 audio ... 2>&1 | grep '\[a\] key-on'
KOF98_B_TRACE=1 portable-kof98 audio ... 2>&1 | grep '\[b\] key-on'
```

## 7. Re-measured 2026-12-08: the ADPCM-A key-on wave is well formed

§3 and §5.1 above count **32 ADPCM-A key-ons against MAME's 0** and call the difference the next
thing to chase. That figure does not reproduce on the current tree: the same command in §6 reports
`ADPCM-A 2178 writes (key-ons 270)` over 2600 frames, and dumping all 270 shows a normal percussion
part rather than spurious retriggers:

| property of the 270 key-ons | measured |
|---|---|
| `start < end` | 270 / 270 |
| sample length | 1,536 … 34,560 bytes (0x600 … 0x8700) |
| per-channel level (`$108+ch`, low 5 bits) | never 0 (range `$08` … `$1f`) |
| pan (`$108+ch` bits 6-7) | 1, 2 or 3 — never 0, which would be silent |
| same channel keyed twice in one tick | 0 |
| shortest re-trigger of a channel | 256 ticks (ch3); every other channel ≥ 5,248 |
| distribution over the six channels | ch0 90, ch1 43, ch2 45, ch3 38, ch4 29, ch5 25 |

So the ADPCM-A side is internally consistent: six channels, real V-ROM windows, audible levels, and
no double-triggering. The `$100` writes that §3 attributed to a driver divergence are not visible as
invalid key-ons here.

**What this does *not* settle.** The MAME side of §3 has not been re-measured — its per-register tap
still segfaults on this machine (§5.4), so `270` has no MAME counterpart in this tree. The honest
statement is "the board's ADPCM-A playback is well formed", not "it now matches MAME". If the
numbers in §3 came from an earlier driver path (before the Z80 window/bank fix in `AUDIO-EVENTS.md`
§19) or a shorter input script, that superseded figure should be treated as historical.
