# Event-by-event: `$27` / `$38` — why this board keys more samples than MAME

Follow-up to `AUDIO-RADAR.md`. That one fixed the pitch; this one answers "why does our driver
trigger samples that MAME never triggers?", by logging the same events in both emulators and diffing
them in order.

## 1. How to get both logs

**This board:**

```sh
KOF98_SND_EVENTS=1 portable-kof98 audio .roms-local --bios .roms-local/bios \
    --frames 2200 --input /tmp/m_in.txt --wav /tmp/ev.wav 2>/tmp/ev_ours.log
```

Each line is one event, in order:

```
E <kind> <z80 clocks> <video frame> <value> pc=<pc> caller=<ret> from=<ret+1>
```

`kind` is `IRQ` (the Z80 took a maskable interrupt and landed on `$0038`), `W27` (YM `$27` write),
`W28` (FM key on/off), `W100` (ADPCM-A key on/off) or `R04` (status read). `caller`/`from` are the
two return addresses on the emulated stack, which name the routine that wrote the register (the
driver writes the chip through the helper at `$26AE`).

**MAME** (`/tmp/evmame.lua`): the same input timeline, a write tap on the audio CPU's I/O ports
`$04-$07` that tracks the address latch by bank, and a read tap on `$0038` / `$194C`. The tap prints
`M <kind> <frame> <value>`; keep the table work minimal, MAME's Lua crashed with a busier script.

Input must be identical — this timeline (`/tmp/m_in.txt`) is coin at 1150, start at 1200 and 1900,
A every 30 frames from 1300.

## 2. What the logs say

### 2.1 The sequence, not the count

After the SM1→M1 handover was modelled (§4), the **order and values** of the `$27` writes match
MAME exactly:

```
ours:  0x30 → 0x3f → 0x2f 0x2f 0x2f → 0x1f → 0x2f …
MAME:  0x30 → 0x3f → 0x1f 0x1f 0x1f → 0x2f → 0x1f …
```

(0x30 = stop both, 0x3f = load/enable both, 0x1f = load A+B, enable A+B, reset A, 0x2f = same plus
reset B.) So the *register values* are right; what differs is **how often**.

### 2.2 The count is the whole difference

Over the same 20 s (1200 frames):

| | this board | MAME |
|---|---|---|
| `$27` writes | **4,238** | **173** |
| `$38` (IRQ vector) entries | **4,230** | **171** |
| last `$27` write | never stops | **frame 149**, then nothing for 1,050 frames |
| `$194C` (M1 timer handler) entries | thousands | **0** |

MAME stops servicing the timer 2.5 s in: 171 interrupts, all while the **BIOS SM1** driver is still
selected, and zero afterwards. From then on its music is driven purely by the 68000's **NMI
commands** into the driver, and the timer IRQ is simply not taken.

### 2.3 Why our extra interrupts key samples

The M1's timer handler is at `$194C`:

```
$194C: PUSH AF/BC/DE/HL/IX/IY
$1954: IN A,($04)          ; YM status
$1956: LD ($FD13),A        ; remembered
$1959: IN A,($06)          ; ADPCM status
$195B: LD ($FD14),A
...
$19A5: LD A,($FD13)
$19A8: AND $01             ; timer A flag?
$19AA: JP Z,$1BA5          ; no -> skip
$19AD: CALL $12EF          ; yes -> $27 = $35 (restart timer A)
```

and `$12EF` is a two-instruction routine: `LD DE,$2735; CALL $26AE` (`$26AE` writes D=register, E=value).
So each timer interrupt that sees the flag restarts timer A, which fires again ~24k Z80 clocks
later: a self-sustaining interrupt loop. MAME never enters this loop, because after the handover its
Z80 does not take the timer IRQ at all.

That loop is also what reaches the sample keys. Forcing interrupts off after frame 200 — the
experiment `KOF98_SND_DI_AFTER=200`, which drops IFF1 from then on — reproduces MAME's behaviour:

| (2200 frames, same input) | normal | `DI_AFTER=200` | MAME |
|---|---|---|---|
| FM key-ons | 16 | **0** | 0 |
| ADPCM-A writes | 11,114 | **127** | ~0 |
| ADPCM-A key-ons | 32 | 26 | 0 |
| FM output peak | 10,978 | 0 | (music still audible) |

So the extra keys are a **consequence of the extra interrupts**, not of a decode bug. The values and
the code path are the same as MAME's; only the interrupt rate differs.

## 3. Where the interrupt state diverges

MAME's last `$27` is `$2f` at frame 149 — load A and enable A are both **set**, so the timer keeps
raising its flag. For the Z80 to ignore it, its `IFF1` must be **0**. Our board ends with
`iff1=true`, so it takes every one.

That state is decided by the **SM1→M1 handover**, which neither emulator resets: the system latch's
bit 5 only swaps the ROM bank at `$0000-$7FFF` under a running Z80 (MAME:
`set_use_cart_audio` → `m_bank_audio_main->set_entry`), so the driver's code path across the switch
depends on the exact PC and RAM at the moment the 68k writes the latch. Anything that shifts that
moment — a few cycles of 68k timing — changes where the Z80 lands inside the cartridge driver.

This is the remaining item: match the handover moment. The instrument to do it is the latch trace
(`KOF98_LATCH_TRACE=1` prints `addr`, `sel`, `bit` and the frame for every `$3A0000` write); ours
flips bit 5 at frames 221/223/232/399/401 in the boot sequence, and the last flip (to cartridge)
is what leaves MAME's driver interrupt-disabled and ours enabled.

## 4. Fixed along the way: the SM1→M1 handover

MAME's model, now replicated:

* on reset `m_use_cart_audio = 0` → the Z80 runs the **BIOS `sm1`** (`neogeo.cpp:166`, `:1638`);
* the BIOS writes `$3A0011` bit 4 → the bank switches to the **cartridge M1**, with **no Z80 reset**
  (`set_use_cart_audio` only calls `set_entry`).

The board used to run the cartridge M1 from power-on and never switch, which is why its `$27` stream
started at the M1's constants (`$30`, `$35`) and never showed the `$3f` that only SM1 writes. With
the handover modelled the stream starts `$30, $3f` like MAME's and the values line up.

Note this is *not* what `kof98recomp` does: that project runs as an AES, which has no board SM1 at
all, and its `audio_select_bios_rom` restarts the Z80 on a switch. On an MVS board the switch is a
bank swap only, so MAME is the better reference here.

## 5. Reproduce

```sh
# our events
KOF98_SND_EVENTS=1 portable-kof98 audio .roms-local --bios .roms-local/bios \
    --frames 2200 --input /tmp/m_in.txt --wav /tmp/ev.wav 2>/tmp/ev_ours.log
grep -E '^E (IRQ|W27)' /tmp/ev_ours.log | head -20

# the experiment that pins the cause
KOF98_SND_DI_AFTER=200 portable-kof98 audio ... --frames 2200   # FM key-ons -> 0

# latch timing during boot
KOF98_LATCH_TRACE=1 portable-kof98 audio ... --frames 600 2>&1 | grep 'sel=5'
```

## 6. Glossary of the registers named here

| | meaning |
|---|---|
| `$27` | timer control: bit0/1 load A/B, bit2/3 enable its IRQ, bit4/5 reset its flag |
| `$28` | FM key on/off: bits 0-1 channel, bit 2 bank, bits 4-7 operator mask |
| `$100` | ADPCM-A key on/off (bank 1 register 0); bit 7 set = key **off** |
| `$38` | Z80 IM 1 interrupt vector; the M1's `$0038` is `JP $0D6B` |
| `$194C` | M1 timer-interrupt handler (reads status into `$FD13`/`$FD14`) |
| `$12EF` | `$27 = $35`: restart timer A (called only when `$FD13` bit 0 is set) |
| `$3A0000` | MVS system latch; `sel 5` = board SFIX + Z80 ROM select (0 = BIOS) |

## 7. Correction: the MAME WAV used here was a test tone, and MAME's own run is silent

Everything above compares *register traffic* with MAME, which is sound. The **audio** comparison that
`AUDIO-RADAR.md` reported ("7-13 s matches MAME's RMS") was not: those recordings were made with
`-sound none`, and in that configuration `-wavwrite` does not record the emulated mixer. It writes a
**test tone** — the same steady ~1.2 kHz sine on every run, with peaks that never depended on the
game:

```
/sound none  : peaks 17665 16048 13836 … (a continuous tone from 4 s)
default      : peaks 0 0 0 0…            (silent for this input)
```

Measured with the default audio module, MAME's output for this input is **silent**, which agrees with
what its register trace has been saying all along:

| MAME, 10 s | observation |
|---|---|
| FM writes (`$30-$BF`, both banks) | **0** |
| FM key-ons (`$28`) | 0 (four writes, all mask 0 = key **off**) |
| SSG volume `$08-$0A` | 178 writes each, **always 0** |
| ADPCM-A `$100` | 4 writes, all bit 7 set = key **off** |
| ADPCM-A total level `$101` | 1 write, `$3F` |
| ADPCM-B `$10-$1B` | 3 control writes, no playback |
| 68k→Z80 command writes (`$320000`) | 0 in that window |

So with this input the cartridge driver never programmes an instrument in *either* emulator. The
practical consequence:

* **MAME cannot be the oracle for "how much sound"** on this input — it is silent. It remains the
  oracle for *when* and *what* registers get written, which is what §2-§4 use.
* Our board is the one that makes noise, because its extra timer interrupts run a code path MAME's
  does not (§2.3), and that path keys ADPCM-A and occasionally FM.
* The audio is therefore **sparse by construction**: measured over a 2,200-frame run the FM solo has
  four bursts (470 ms to 2.27 s, 5.2 s of audio in 44 s) and the full mix has 19 bursts (12.2 s of
  55.8 s). That is what "only a little pulse-like sound" is: a handful of ADPCM-A hits plus the odd
  FM note, not a broken mixer.

### What the next step has to be

The mixer, the pitch and the levels are now right; what is missing is a **song being queued at all**.
The chain to watch is the driver's own, not the chip's:

| state | meaning |
|---|---|
| `$FA1D` | non-zero while a BGM segment is being played (it stays 0 here) |
| `$FA1E` | the current segment pointer |
| `$FD89` | the M6 sequencer's channel pointer (KOF '98 moves it even with no song) |
| `$0799` | the EOS consumer that starts the next segment while `$FA1D != 0` |

All of them are printed by `KOF98_STATE_EVERY=<n>`. The question to answer next is what makes the
68k hand a song to the driver in the first place (a command byte plus a song number), which is a
*music-driver* question, not an audio-path one.
