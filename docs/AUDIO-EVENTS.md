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

## 8. The song chain: where "no BGM" actually stops

`AUDIO-RADAR.md` and §7 end with "no song is queued (`$FA1D` stays 0)". This section maps the chain
that is supposed to queue one, read out of the M1 (`m1.bin`, same CRC as MAME's `242-m1.m1`) and
confirmed with the `visited` map after a 2,400-frame coin+start+A run.

### 8.1 The main loop and the sequencer

```
$011D: EI
$011E: CALL $012B        ; sequencer tick -> A
$0121: LD ($FD18),A      ; remembered as the "current command"
$0124: CALL $0175        ; dispatcher
$0127: EI
$0128: JP $011D          ; loop
```

`$012B` returns one byte per tick, from one of two rings:

```
$012B: A = (++$FDCA)                    ; a free-running counter
       B = $FDDC ; A = $FDDB ; CP B
       JR NZ, $0155                     ; the "write-behind" ring
       ; equal: play from the command queue
       while ($FD66 == $FD67) spin
       A = $FD25[++$FD66 & $3F]         ; 64-byte command queue
       RET
$0155: A = $FDCB[(++$FDDB) & $0F]       ; 16-byte script ring
       RET
```

`$0175` then dispatches: `CP $20` / `JR NC,$017C` — commands below `$20` go through the table at
`$0D6B` (entry `A` = `$FD18`), the rest through the `$017C` handler. **Weather the song starts is
decided by these bytes**, not by the chip.

### 8.2 The piece that never runs

The ring is filled by a streamer at `$2170`:

```
$2170: LD B,(HL)                  ; next byte from the script pointer
$2178: A = $FDDC ; AND $0F ; E = A
$2181: HL = $FDCB ; HL += E
$2185: LD (HL),B                  ; $FDCB[$FDDC & 15] = command
$2189: INC ($FDDC)                ; advance
$218A: LD SP,($0C7B)              ; restore the driver's stack
$218E: JP $1BA5                   ; back to the main loop
```

Measured after a 2,400-frame run to a match:

| address | what it is | executed? |
|---|---|---|
| `$012B` | sequencer tick | **yes** |
| `$0175` | dispatcher | **yes** |
| `$1CBB` / `$1CBA` | jump-table entry into the streamer | **yes** |
| **`$2170`** | **writes a command into `$FDCB`** | **no** |
| `$070C` / `$071B` / `$072B` / `$0745` | ADPCM-B segment start (writes `$11 = $C0`, `$1B = level`) | **no** |
| `$0799` | EOS consumer that chains the next segment | **no** |

So the driver runs its sequencer and dispatcher, reaches the streamer's entry, and then **never
writes a command into the ring**. With an empty (all-zero) ring every tick returns 0, which
dispatches to `$0DD7` and plays nothing; `$FA1D` (a BGM segment is playing) therefore stays 0, and the
ADPCM-B start routine is never entered — which is also why `$11` is never written and the ADPCM-B
path is silent in both emulators.

### 8.3 What this rules out

* **Not the mixer.** With `KOF98_ADPCM_B_PAN=C0` (forcing the pan the driver would set) ADPCM-B
  contributes only 12.6k live samples (0.6% of the run) at peak 416: there is no streamed music to
  unmute.
* **Not the chip model.** FM/SSG/ADPCM-A/B levels are now measured against ymfm's own formulas, and
  the pitch has a regression test.
* **Not the 68k→Z80 link.** 86 commands reach the driver in 2,400 frames (`$320000`, values
  `01 03 07 09 20 21 22 7f …`), and `$0066`/`$0E20`/`$0FFE` are all reached.

The next step is inside `$2170` and its caller: what should fill the script pointer before the
streamer runs. The instrument is already in place — add the address to the `visited` probes in
`cli.rs` (the "M1 song chain" line) and keep walking the callers.

### 8.4 Correcting an earlier read of `$FD18`

`$FD18` is **not** a 0..15 command id. `$0D6B` indexes `$0D7B + 2*$FD18`, but the values observed
(`$71`, `$7F`, `$3C`, `$C4`) only take that path when the byte is below `$20`; `$0175` sends
everything else to `$017C`. The table walk still works for the small values (`$07 → $1064`,
`$09 → $1079`), which is what the earlier note relied on.

## 9. Inside the M1 music engine (and the number that explains "sparse")

§8 showed the song streamer never writes its ring. This section goes one level up and measures the
engine that *is* running, because that is where the audible output comes from.

### 9.1 The interpreter

```
$1C4F: CALL $25C5                 ; channel/pointer bookkeeping
       JR NC,$1C5E                ;   (fallthrough when it is not the end)
       LD DE,$1C4F ; PUSH DE     ; loop-back address
$1C62: CALL $1C77                 ; fetch one opcode -> A
$1C65: CP $FF ; RET Z             ; $FF ends the script
$1C68: LD (IX+0),$05
$1C6C: LD BC,$1C8A
$1C6F: EX DE,HL
$1C70: ADD A,A ; ADD A,A          ; index * 4
$1C72: LD L,A ; LD H,0
$1C75: ADD HL,BC
$1C76: JP (HL)                    ; dispatch
```

`$1C77` is the important part:

```
$1C77: LD A,(HL) ; AND $C0 ; CP $C0 ; JR Z,$1C82
$1C7E: LD A,(IX+1)                ; NOT >= $C0: reuse the previous opcode...
$1C82: LD A,(HL) ; AND $3F        ; ...and take the low 6 bits as the parameter
$1C85: LD (IX+1),A                ; remember it
$1C88: INC HL ; RET
```

So bytes `>= $C0` carry their own opcode in the low 6 bits; bytes `< $C0` are **parameters** for the
previous opcode. That is why the log at `$1C65` (the value actually dispatched) never exceeds `$3F`.

`$1C8A` is a 4-byte-slot jump area: slots 0..~0x0F are `EX DE,HL; JP handler`
(`op 0 -> $1DCB`, `op 3 -> $2050`, `op 8 -> $2100`, `op 0x0C -> **$2170**` — the ring writer of §8),
and the slots for higher opcodes are in-line code that coexists in the same bytes.

### 9.2 What the engine actually runs (2,400 frames, coin + start + A)

`KOF98_SND_EVENTS=1` also logs the dispatched opcode (`E OP <clock> <frame> <op> pc=…`):

| opcode | dispatches | note |
|---|---|---|
| `$39` | 1,144 | enters `$1D6C`: `LD A,($FD17)` then compares with `$05`, `$08`, `$0E` |
| `$3B` | 889 | same family |
| `$2C` | 12 | |
| `$2A` | 12 | |
| `$FF` | 12 | **end of a channel script** |
| others | few | |

So the interpreter ticks at ~53 opcodes/s and the scripts do run to their end. What it does **not**
produce is notes: over the same run there are only **52 writes to `$28`**, of which **16 are key-ons**
(the rest are the mask-0 key-offs), i.e. ~0.4 notes/s.

The note handlers are reached from `$19EF` (the most common caller in the `W28` log), and the branch
they take is decided by `$FD17` — which is **live**, not stuck:

```
f600  fd17=0d   f1000 fd17=0e   f1400 fd17=01
f1600 fd17=02   f2000 fd17=0e   f2200 fd17=01
```

`$FD17` is written at `$1944` from the return value of `$0AB6`, and `$FD18` (the dispatched value)
moves through `$21`, `$7F`, `$33`, `$71`, `$3C`, `$11` over the run. So the command path is alive and
the engine follows it; the songs it is given are just very short on notes.

### 9.3 Where this leaves the investigation

The remaining gap is now **not** "the driver is dead" and **not** "the mixer is wrong" — it is the
note-producing path behind `$FD17`/`$0AB6`:

1. `$0AB6` computes what `$FD17` becomes. Reading it is the next static step.
2. `$1D6C` then compares `$FD17` with `$05`/`$08`/`$0E` and branches to `$10B3` for the "short" cases.
   If `$FD17` never reaches the value that selects a *note* branch, the engine plays only the sparse
   parts we hear.
3. The 16 key-ons prove the note path itself works (`$28 = $F1`, mask `$0F`), so this is a gating
   question, not a decode question.

Everything in this document is reproducible with the three switches named in §5, plus
`KOF98_AUDIO_SOLO`, `KOF98_FM_REGS`, `KOF98_ADPCM_B_PAN` and `KOF98_Z80_IFF_TRACE`.

## 10. The note engine: 99.75% of its calls are note-*off*

Following `$FD17` down to the sound-producing code closes the loop with §8.

### 10.1 `$0AB6` — where `$FD17` comes from

```
$0AB6: BIT 7,A
$0AB8: JP M,$0ABD
$0ABB: ADD A,B
$0ABC: RET             ; A = A + B, flags untouched
$0ABD: ADD A,B
$0ABE: OR A
$0ABF: RET             ; same sum, flags updated
```

So `$FD17 = C + B` (the caller does `LD A,C`, and B was loaded just before). The two returns differ
only in whether the flags are refreshed — that is the `EX AF,AF'` dance at `$1943-$1948` around
`LD ($FD17),A`. `$FD17` is therefore a small index (a channel plus a base), not a note.

### 10.2 The note dispatcher at `$0368`

```
$0368: LD A,($FD99)      ; mode: 0 = one path, non-zero = the other
...
$037A: LD A,D            ; D = the note value handed in
$037C: JP Z,$03AA        ; D == 0 -> NOTE OFF
$037F: JP $0391          ; D != 0 -> $1FD5 -> $03F5 -> $0232  (key on)
```

`$03AA` is inside the note-off routine: `$03A7` reads `$26FF[channel]` (a per-channel mask), writes
`$80 | mask` to bank-1 register 0 (`$26C9`, ports `$06/$07`) — **bit 7 set is key-off in ymfm** — then
clears the ADPCM flag register `$1C` (`$26E5`).

### 10.3 Measured over 2,400 frames (coin + start + A)

| counter | value |
|---|---|
| note-on path (`$0391`) | **31** |
| note-off path (`$03AA`) | **12,153** |
| real note entry `$0368` (with a note value) | **2** (value `$F0`) |

So 99.75% of the dispatcher's work is switching channels **off**, and the entry that carries a real
note value is essentially unused. The two opcodes the interpreter spends its time in — `$39` (1,144×)
and `$3B` (889×) — reach it like this:

```
$1D6C: LD A,($FD17) ; ... ; CP $0E ; JR NZ,$1DA5
$1DA5: SUB $08 ; LD C,A              ; channel = $FD17 - 8
$1DAD: ... $1DB0: LD HL,$F9DB ; stride 5 per channel ...
$1DC5: OR A ; RET NZ
$1DC7: LD A,C ; JP $03A7             ; NOTE OFF for that channel
```

i.e. **`$39`/`$3B` are "switch a channel off", and they are 96% of everything the engine dispatches.**

### 10.4 Conclusion, and the single remaining fix

§8 found that the song streamer (`$2170`) never runs, so the driver's command ring is never filled.
§10 shows the consequence from the other side: with no song loaded, the interpreter is fed bytes that
resolve to the note-off opcode, and the note path is effectively never asked to play. The chip, the
mixer, the pitch, the levels and the 68k→Z80 link are all measured correct; the music is missing
because **nothing ever loads a song into the driver**.

The fix therefore belongs upstream of everything touched so far: find what writes the script pointer
consumed at `$2170` (`LD B,(HL)` with `HL` from the channel struct at `$F9DB`) and why it is never
set. `KOF98_SND_EVENTS` (`E OP`), the two `visited` probe lines and the note-path counters added here
are the instruments for that; nothing else about the audio path needs changing.

## 11. Correction: songs *are* loaded and played — and the command protocol that does it

§8/§10 concluded "nothing ever loads a song". That is wrong, and the command path shows why: the
driver does load and start songs. What follows is the actual protocol, read out of the M1 and measured.

### 11.1 The command protocol

`$0066` (NMI) takes the byte the 68k latched and:
- `1` → `$0DBB` → reply 0, `SP=$FFFC`, `PUSH $0E20`, `RETN` (re-enter the driver's init),
- `3` → `$0DC9` → the same with `$0FFE`,
- anything else → queued into `$FD25[]`.

The dispatcher is `$0175`:

```
$0175: CP $20 ; JR NC,$017C     ; < $20  -> $0D6B table
       JP $0D6B
$017C: LD D,A ; SUB $20 ; LD E,A ; LD A,D ; LD D,0
       LD HL,$3038              ; cmd -> action table (ROM)
       ADD HL,DE
       LD A,(HL) ; OR A ; RET Z ; DEC A
       JP Z,$0D6B ; DEC A ; JP Z,$01A4 ; DEC A ; JP Z,$01D3
       DEC A ; JP Z,$06CD       ; action 4
       DEC A ; JP Z,$0AC0       ; action 5
```

So the action codes are:

| `$3038[cmd-$20]` | target | meaning |
|---|---|---|
| 0 | — | nothing |
| 1 | `$0D6B` | opcode table |
| 2 | `$01A4` | channel-0 housekeeping (commands `$20..$56`) |
| 3 | `$01D3` | other |
| 4 | `$06CD` | ADPCM-B segment start |
| 5 | **`$0AC0`** | **song loader** |

The table's non-zero entries are `$20..$4B`, `$50..$56` → 2, and **`$65`, `$70..$73`, `$7A`, `$7F` → 5**.

### 11.2 The song loader (`$0AC0`), and it works

```
$0AC0: A = $FD18 -> $FD19 ; CALL $0B62
$0ACA: HL = $3118 ; E = ($3118)          ; base = $60 (song 0)
$0ACE: A = cmd - $60 ; HL = ($2E00)      ; pointer table = $331E
$0AD5: HL += 2*A ; HL = word at HL       ; song pointer
$0ADC: RET Z                             ; 0 = no such song
$0ADD: compare $FD19 with $329D ($7F), check $FD12
$0AF8: B = song[4]                       ; the song's priority
$0AF9: if $FD0A != 0 and $FD0B > B -> RET (a higher-priority song wins)
$0B04: $FD0B = B ; $FD0A = $FF ; CALL $0C6D (silence) ; IY = $D121, 4 channels
```

`$7F` is a real song id: index `$1F`, entry at `$335C` = **`$774B`**, a valid header with four
channel pointers (`$7759`, `$77A2`, `$77E3`, `$7824`).

Measured over 2,400 frames with a coin+start+A input:

| exit | count |
|---|---|
| `$0ADC` no such song | 5 |
| `$0AED` a higher-priority song is playing | 0 |
| `$0B0D` **song start** | **5** |
| `$10B3` stop-all (clears `$FD0A`) | 1 |

and the interpreter is seen fetching real song bytes: `$7B57`, `$7D3E`, `$7DD9`, `$7E78`, with real
opcodes (`$26`, `$07`, `$2C`, `$08`, `$31`, `$03`, `$2A`, `$0E`). The channel work area is `$D121`
(four 8-byte entries), **not** `$F9DB` — that one is a different, note-off-only structure, which is why
its write probe only ever saw zeroes.

### 11.3 What this means for the audible result

Songs start (5×) and are read, so the remaining question is narrower than "no music": playback begins
and then **stops** (`$FD0A` ends 0, and one stop-all is recorded), and the note dispatcher spends
99.75% of its calls in the note-off path (§10). The next step is which call clears `$FD0A` and what
makes the engine's note values 0 — both now have counters (`stop_all`, `song_*`, `note_*`) and a
pointer log (`[op] <op> from <addr>`).

## 12. What actually stops the music, and the full command table

### 12.1 The complete `$3038` action table

| command | action | target |
|---|---|---|
| `$20..$56` (51 entries) | 2 | `$01A4` (channel-0 housekeeping) |
| `$65`, `$70`, `$71`, `$72`, `$73`, `$7A`, `$7F` (7) | 5 | **`$0AC0` song loader** |
| `$C0..$FF` (64 entries) | 3 | `$01D3` |
| everything else | 0 | ignored (`RET Z`) |

### 12.2 Timeline of "a song is playing" (`$FD0A`), 2,400 frames

`KOF98_SND_EVENTS=1` logs every write to `$FD0A`/`$FD0B`/`$FD12` with its frame and the pc that did it:

```
[song] f1166 $fd0a = 0xff pc=$0b0a      <- loader starts a song
[song] f1202 $fd0a = 0x00 pc=$00c2      <- wiped, 36 frames later
[song] f1455 $fd0a = 0xff pc=$0b0a
[song] f1455 $fd0a = 0xff pc=$0b0a
[song] f1503 $fd0a = 0xff pc=$0b0a
[song] f1512 $fd0a = 0xff pc=$0b0a
[song] f1642 $fd0a = 0x00 pc=$10d2      <- stop-all, and nothing after
```

Two different destroyers:

* **`pc=$00C2` is an `LDIR`.** The driver's reset path does `LD BC,$05DD` / `LDIR` — it copies
  1,501 bytes over its own state area, so `$FD0A..$FD12` are inside the block and get zeroed. That
  happens at frames 224, 401, 403, 1152, 1154 and 1202, i.e. **right after the coin (1150) and the
  start (1200)**.
* **`pc=$10D2`** is `$10B3`'s tail (`XOR A; LD ($FD0A),A; JP $0C6D`), the explicit "stop everything".

### 12.3 Where the resets come from

The 68k side (`KOF98_CMD_TRACE` logs each `$320000` write with the pc that did it):

| sender | commands |
|---|---|
| `$C1201A`, `$C112A2`, `$C1241E` | `$01`/`$03` — **BIOS** boot |
| **`$00087C`** | **`$01`** — cartridge, on the coin and on the start press |
| `$007A6C` | `$03`, `$07`, `$09`, `$20`, `$21`, `$22`, `$28`, `$7F`, … |

`$00087C` disassembles (word-swapped) to `13 FC 00 01 00 32 00 00` = `MOVE.B #$01,$00320000`, i.e.
**the cartridge resets the sound driver when a coin is inserted and when START is pressed**. That is
what kills the song that was just started at frame 1166.

### 12.4 After the match starts, the 68k sends a stream the driver ignores

From frame ~2200 (a live match, `$10A786 = 1a`) the 68k keeps writing `$320000` every ~30 frames,
but with **`$1A`, `$1E`, `$1D` and `$AE`**:

* `$1A`/`$1E`/`$1D` are `< $20`, so they go to the `$0D6B` opcode table;
* **`$AE` is indexed as `$3038[$AE-$20] = $3038[$8E] = 0`, so the driver drops it.**

So the game is *talking* to the sound board throughout the match, but the song loader (`$65/$70..$73/
$7A/$7F`) is never asked again. The open question is therefore narrow and specific: **what does that
`$1A $1E $1D $AE` group mean, and should `$AE` reach the loader** (it looks like a pointer payload —
`$1E1A`, `$AE1D` as two words — rather than four independent commands).

Instruments for that: `KOF98_CMD_TRACE` (68k command + pc + frame), `KOF98_SND_EVENTS`
(`[song]`, `[op]`, `[chw]`, `E OP/IRQ/W27/W28/W100`), and the loader/note counters in the `audio`
summary.

## 13. The cartridge's sound queue, and what it sends during a match

### 13.1 `$7A46` is a ring-buffer of command bytes

The cartridge has exactly **one** place that writes the sound latch (`$7A66`,
`MOVE.B D0,$00320000`; a full scan of the swapped P ROM finds no other). It is fed by `$7A46`, which
the main loop calls once per frame from `$A46E` (`JSR $00007A46`, return address `$00A474`):

```
$7A46: MOVEQ #0,D0
$7A48: LEA (0x5940,A5),A0        ; A5 = $108000 -> the queue is $10D940
$7A4C: D0 = ($10D939)            ; read index
$7A50: CMP.B ($10D938),D0        ; against the write index
$7A54: BEQ  $7A6C                ; empty -> return
$7A56: ADDQ.B #1,($10D939)       ; advance the read index
$7A5A: D0 = (A0,D0.W)            ; take one byte
$7A5E: BEQ  $7A4C                ; 0x00 is skipped
$7A60: CMPI.B #1,D0 ; BEQ $7A6C  ; 0x01 is skipped too
$7A66: MOVE.B D0,$00320000       ; send it
```

So every byte the 68k sends is one queue entry, and the game writes them into `$10D940` from wherever it
wants sound.

### 13.2 What it sends once a match is running

From frame ~2200 (`$10A786 = 1a`) the queue delivers, every ~30 frames, the four bytes
`$1A`, `$1E`, `$1D`, `$AE`. Decoded:

| byte | route | handler |
|---|---|---|
| `$1A` | `< $20` → `$0D6B` table | `$0EAA` — SFX 1 (`IX = ($102A)`, `$FD68`/`$FD19` set, `JP $0204`) |
| `$1D` | `< $20` → `$0D6B` table | `$0EF2` — SFX 2 |
| `$1E` | `< $20` → `$0D6B` table | `$0ED4` — SFX 3 (`IX = ($142A)`) |
| `$AE` | `>= $20` → `$3038[$8E] = 0` | **dropped** |

So during a match the game is asking for **sound effects only**. It never puts a song id (`$65`, `$70..$73`,
`$7A`, `$7F` — the seven entries that reach the loader) on the queue after the coin, which is exactly why
the mix has hits and no BGM.

### 13.3 Where that leaves things

The audio path is now measured correct end to end (chip, mixer, pitch, levels, Z80 link, command decode),
and the *reason* there is no background music is a **game-state** question, not an audio one: in this run
the cartridge never requests a song. The next thing to check is therefore on the 68k side — what writes the
queue's write index (`$10D938`) and under which condition a song id is chosen; `KOF98_CMD_TRACE` already
prints every byte with its frame, and `KOF98_WATCH_CHANGE=10d938` can watch the queue's producer.

## 14. The "radar" sound: `ED A3` was decoded as `CPD`, so instruments were never programmed

This is the fault behind "only a little bit of radar-like sound", and it is a plain interpreter bug.

### 14.1 The symptom, measured

Soloing FM and measuring the burst structure and pitch showed a **sustained tone at a fixed 198 Hz**
(4 bursts of 0.5-2.3 s over 40 s), i.e. a drone rather than notes. And a register-write census showed
the driver wrote **no `$30-$8F` registers at all** — no MULT/DT, no AR/DR/SR/RR. With those at 0 the
chip can only produce a bare sine.

### 14.2 The trail: 119,474 orphan latches

The YM register pairs are always "latch address (`$04`), then write data (`$05`)". Counting them
showed a 4.3:1 imbalance:

| | before |
|---|---|
| `$04` address latches | 156,013 |
| `$05` data writes | 36,539 |
| latches followed by another latch | **119,474** |

`KOF98_YM_PORTS=1 KOF98_YM_PORTS_FROM=1400` printed the culprit: a loop at M1 `$14E9` latching
`$0D, $11, $15, $19, $1D, $21, …` in steps of 4 with **no data writes between them**:

```
$14E0: ADD A,$30          ; the operator's register base
$14E8: DI
$14E9: OUT (C),A          ; latch the address
$14ED: ED A3              ; OUTI  -> send (HL) to the port
$14F4: ADD A,$04          ; next operator
$14F7: DJNZ $14E7
```

So the driver was uploading an instrument block with **`OUTI`**, and the latch was the only half that
took effect.

### 14.3 The bug

`ED A3` is `OUTI`. The interpreter's `ED` table had:

| opcode | real | ours (before) |
|---|---|---|
| `ED A0` | LDI | LDI ✓ |
| `ED A1` | CPI | CPI ✓ |
| `ED A2` | **INI** | LDD ✗ |
| `ED A3` | **OUTI** | CPD ✗ |
| `ED A8` | LDD | LDI ✗ |
| `ED A9` | CPD | CPI ✗ |
| `ED AA` | **IND** | LDD ✗ |
| `ED AB` | **OUTD** | CPD ✗ |
| `ED B0/B1` | LDIR/CPIR | (with the block above) |
| `ED B2/B3` | **INIR/OTIR** | decoded as LDDR/CPDR ✗ |
| `ED B8/B9` | LDDR/CPDR | — |
| `ED BA/BB` | **INDR/OTDR** | — |

`INI/OUTI/IND/OUTD` and their repeating forms simply did not exist, and `LDD`/`CPD` lived on the wrong
opcodes. So every `OUTI` ran as a block *compare*: no I/O write, no data, and the FM operators kept
AR/DR/SR/RR/MULT = 0.

### 14.4 After the fix

| | before | after |
|---|---|---|
| `$04` / `$05` | 156,013 / 36,539 | **43,414 / 43,365 (1:1)** |
| orphan latches | 119,474 | **49** |
| FM register writes | `$41-$4D`, `$B1/B2/B5/B6` | **`$31/$35/$39/$3D`, `$51…`, `$61…`, `$71…`, `$81…$9D` — the full operator set** |
| FM key-on operators | `ar=[0,0,0,0] dr=[0,0,0,0] …` | `ar=[26,24,20,20] dr=[8,3,7,16] sr=[1,1,1,1] sl=[3,5,9,5] rr=[11,8,12,10]` |
| FM solo shape | 4 bursts, 5.2 s, constant 198 Hz | **16 bursts at 202/66/70/604/806 Hz** |

So the FM now carries real instruments with envelopes and varying pitch instead of a fixed drone. It is
still sparse and quiet, because the envelope model here is linear while ymfm's is exponential (a note
with `DR=8` decays much faster in this model), which is the next thing to port.

Pinned by `z80::tests::ed_opcodes_decode_as_ini_outi_ind_outd_not_ldd_cpd`.

## 15. Porting ymfm's exponential envelope (from MAME's vendored copy)

With §14 done (instruments finally programmed) the remaining gap was the **shape** of a note: the
envelope here was a linear ramp in dB per sample, so duration and level did not match the chip. The
fix is a line-by-line port of ymfm's EG, read from `games/mame/3rdparty/ymfm/src/ymfm_fm.{h,ipp}`
(the same source MAME builds against).

### 15.1 What was ported

| ymfm | here |
|---|---|
| `s_power_table` (256 × 10-bit mantissa) + `attenuation_to_volume` | `POWER_TABLE` / `attenuation_to_volume`, generated by extraction from the source (no hand-typing) |
| `s_increment_table` (64 × 4-bit nibbles) + `attenuation_increment` | `INCREMENT_TABLE` / `attenuation_increment` |
| `effective_rate(raw, ksr) = raw == 0 ? 0 : min(raw + ksr, 63)` | inline in `cache_rates` |
| `keycode = (block_freq >> 10 & 0xF) << 1 \| bitfield(0xfe80, block_freq >> 7 & 0xF)` | `cache_rates` |
| `eg_rate[ATK] = eff(ar*2)`, `DEC = eff(dr*2)`, `SUS = eff(sr*2)`, `REL = eff(rr*4 + 2)` | `cache_rates` |
| `eg_sustain = sl \| ((sl+1) & 0x10)`, `<< 5` | `cache_rates` |
| `clock_envelope(env_counter)` (fraction test, increment, attack vs decay/sustain/release) | `clock_envelope` |
| `m_env_counter` with `EG_CLOCK_DIVIDER = 3` | `env_counter`, advanced once per sample and skipped at `& 3 == 3` |
| `envelope_attenuation = min(env + total_level, 0x3ff)` | `envelope_attenuation` (TL × 8) |

The operator output now goes through `attenuation_to_volume(env_att << 2)` instead of a linear gain,
and the FM mix shift changed from `>> 3` to `>> 1` because an operator is now 14-bit (±8191) like ymfm
rather than ±32767.

### 15.2 One subtlety that bit twice

`clock_envelope`'s attack step is `m_env_attenuation += (~m_env_attenuation * increment) >> 4` in
ymfm. `m_env_attenuation` is 16-bit there, so it is promoted to `int` and `~env` is
**`-(env + 1)`**: the attenuation *decreases* exponentially toward 0.

Reading it as "0x3ff − env" inverts the direction — the note fades *out* while "attacking", which is
what a first attempt did: FM peak fell to 3844 and only 43k live samples came out. With the correct
sign the same run gives **peak 11,190 and 313k live samples**, and a note's envelope now reads
`11183 → 9318 → 8674 → 8086 → … → 1700` over ~200 ms, converging on the sustain level `SL = 3`.

### 15.3 Where this leaves the sound

FM now has real instruments *and* the chip's own envelope shape, so a note sounds like a note. What is
still missing is the **song**: §13 measured that during a match the cartridge only sends SFX ids
(`$1A/$1E/$1D/$AE`) and never a song id, so there is an announcer and hits but no BGM. That is a
game-state question on the 68k side, not an audio one — everything from the queue to the chip is now
accounted for.

Numbers from a 2,400-frame coin+start+A run: FM peak 11,190 (313,426 live samples), ADPCM-A peak
14,600, mix peak 7,850, rms 599; tests 98/98 and `selftest` 24/24.

## 16. The queue carries 16-bit entries, and the song *is* requested

§13 read the wire bytes and concluded "the game only asks for SFX". That was wrong: the queue holds
**words**, and the drain splits them.

### 16.1 The queue, read straight out of work RAM

`KOF98_SNAP_AT=2399` dumps work RAM; `$10D938` is the queue's header:

```
$10D938: 7c 78   write index $7C, read index $78   (4 entries pending)
$10D93A: 00 35   (a word of scratch)
$10D940: 03 01 01 01 01 01 00 07
$10D948: 00 20 00 22 00 7f 03 01
$10D950: 01 01 01 01 01 00 07 00 09
```

So `$10D940` is a ring of **16-bit entries**, the writer (`$7AB6`, `MOVE.W`) stores a word and the
write index advances by 2, while the drain `$7A46` reads it **one byte at a time**:

```
$7A5A: D0 = (A0,D0.W)    ; one byte
$7A5E: BEQ $7A4C         ; $00 is skipped
$7A60: CMPI.B #1,D0
$7A64: BEQ $7A6C         ; $01 is skipped
$7A66: MOVE.B D0,$00320000
```

That is why the wire shows `$1A/$1E/$1D/$AE` for a word pair like `$1A1E` and `$1DAE`: those are the
low bytes of `$xx1A`-style words, and every `$00`/`$01` byte is dropped on the way out.

### 16.2 What is really in the queue

The dump above contains `$0003`, `$0101`, `$0101`, `$0007`, `$0020`, `$0022`, **`$007F`**, `$0301`,
`$0101`, `$0101`, `$0007`, `$0009`. Decoded with the M1's own tables:

| entry | low byte | route |
|---|---|---|
| `$0003` | `$03` | `$0DC9` — **re-enter the driver at `$0FFE`** |
| `$0007` | `$07` | `$1064` (timer/mode) |
| `$0020`, `$0022` | `$20`, `$22` | action 2 (`$01A4`) |
| **`$007F`** | **`$7F`** | **action 5 — the song loader** |
| `$0301`, `$0009` | `$03`, `$09` | driver re-entry / `$1079` |
| `$0101` | — | both bytes are `$01`, so the drain sends nothing |

So the game **does** ask for the song (`$7F`), which is consistent with the loader starting five times
(§12). It is also sending `$03` — a driver **re-entry** — repeatedly, and §12 measured that the M1's
reset path runs `LD BC,$05DD / LDIR` over its own state, which zeroes `$FD0A` ("a song is playing").
So the song starts and is then wiped by the next re-entry.

### 16.3 The next question, sharply stated

Every ~30 frames the queue carries `$0003` (driver re-entry). That is not something a working handshake
should do; the 68k reads the driver's reply about `860,000` times in a run, so the handshake traffic is
enormous. The next step is to check what the 68k is waiting for: it resets the driver, presumably
because the reply it expects never arrives in the form it wants, and the reset in turn kills the song.

Instruments: `KOF98_CMD_TRACE` now also logs the queue's index writes and word writes (`[queue]`,
`[queue16]`), and `[snd]` prints the reply byte.

## 17. The command timeline: music before the match, only sound effects during it

With the queue's 16-bit entries properly decoded (§16) the whole command stream can be placed on a
timeline. Over a 2,400-frame coin+start+A run:

| word | frames | meaning |
|---|---|---|
| `$0301` | 224, 402, 1153, 1201 (twice each) | driver **re-entry** (`$03`): boot, coin, start, and once right after start |
| `$0071` | 1421, 1451, 1481, 1511, 1690, 1691, 1709, 1721 | **song** (`$71` = loader index `$11` → `$789E`) — the attract/how-to-play phase |
| `$1a1e`, `$1dae` | 2145 … 2385, every 30 frames | **sound effects** (`$1A`/`$1D` + parameter) — the match phase |
| `$0009`, `$0007`, `$0020` | scattered | mode / timer |

So the picture is now exact:

* the re-entries are **not periodic** — they happen at boot, coin, start and once after start, which is
  ordinary "re-initialise the sound driver at a game event" behaviour, and each one does wipe the
  driver state (`$0FFE` ends in `JP $0000` → the `$F800..$FDDD` `LDIR` clear);
* the **song is requested before the match** (`$71` eight times between frames 1421 and 1721) and the
  loader starts it — this is the music that can be heard in the attract/menu, and it is what the
  re-entry at 1201 interrupts;
* once a match is running (frame 2200 onward) the queue carries **only SFX**, never a song word.

### 17.1 What that means

The audio path is complete and measured: queue → M1 driver → YM2610 (FM with ymfm's envelope, ADPCM-A
voices, SSG) → mix. The missing match BGM is therefore **the game not asking for it** in this run.

The next question is a 68k one, and it is narrow: what makes KOF '98 choose a stage song at match
start. The queue's own vocabulary is fixed by the table at `$0A9BCE` (`[10] = $007F`, and the game
builds `$1Axx`/`$1Dxx` dynamically for effects), so the song id must be enqueued by whatever runs the
stage load — that routine is where to look next, with `KOF98_CMD_TRACE` printing every word and its
frame.

## 18. A long run: the match itself is silent, and the post-round song does not start

Extending the run to 6,000 frames (101 s) changes the picture again, so it is worth writing down
exactly what happens.

### 18.1 Timeline of a whole session

| frames | what |
|---|---|
| 224 / 402 | boot / coin: driver re-entry |
| **1166** | song `$7F` starts (attract) |
| **1201** | **driver re-entry** (`$03`) — wipes `$F800..$FDDD`, killing that song |
| 1421-1721 | song `$0071` requested eight times; this is the audible music |
| 2145-2385 | SFX every 30 frames (`$1a1e`, `$1dae`) as the match begins |
| **2500-5000** | **a live match** (`inmatch = 1a`, round timer 53 → 03) |
| **5184** | round timer reaches 0; the game enqueues **`$0065`** (a song) |
| 5500 | `inmatch` 1a → 01: the round is over |

### 18.2 Measurements

* **Audio is present only in seconds 7-24** of the 101-second run (per-second peak scan of the WAV);
  from 24 s to the end the mix is *exactly* zero. So the whole match (42-84 s) is silent, including the
  SFX the queue is delivering.
* **The queue does drain**: work-RAM snapshots at frames 5180, 5400 and 5599 all show write index ==
  read index, so every entry the game enqueued was sent to the Z80, `$0065` included.
* **The loader starts only once** in the whole run (`start 1`, `no_entry 1`), and `$FD19` ends at
  `$18`; so `$0065` was delivered but did not reach `$0AC0`.

### 18.3 What that points at

The driver's state is wiped by the `$03` re-entry at frame 1201 and is then never rebuilt into a state
that can play anything: the SFX commands that follow are delivered and decoded (§17) but produce no
audio, and the song enqueued at 5184 does not reach the loader.

So the most useful next step is no longer "find where a song is requested" — it is **what the driver
needs after a `$03` re-entry**: the re-entry runs `$0FFE` → `JP $0000` → `$00B0`, which clears
`$F800..$FDDD` and re-initialises. Comparing the driver's RAM right after that clear with the state it
had before the wipe (a `KOF98_SNAP_AT` diff of `$F800-$FFFF` is enough) will show which initialisation
the model is missing — that is what leaves every later command silent.

## 19. The real bug: ROM bank selects read a moved-out Z80, so every banked window read offset 0

§18 pointed at "what the driver needs after a `$03` re-entry". That was the wrong tree. The driver
*was* re-entering; the failure was that **every read through a banked ROM window returned offset 0**, so
song data and song pointers decoded as garbage.

### 19.1 The symptom, measured precisely

- `$1DB0` (the note-off "mute one channel" routine) burned ~78 % of a frame at f1500: the Z80 PC
  histogram put ~3,938 of ~5,000 samples in bucket `$1db0`. The command queue (`$FD25`, indices
  `$FD66`/`$FD67`) stopped draining (`rd` frozen at `$0b` while `wr` kept growing), so no song started
  after f≈1380 — hence the silence from second 24 on.
- A sequential trace showed the interpreter jumping to `$1D72`, the *middle* of `JP Z,$10B3`. At `$1D72`
  the bytes `10 FE` are `DJNZ $1D72` (a delay loop), so it spun, fell through into `$1DA5`/`$1DB0`, and
  treated the dispatch index (`A=$3A`) as a channel count (222 iterations per call).
- That index came from the music interpreter's 4-byte jump table at `$1C8A`, which has exactly **53
  entries (0..52)**; `$1C76: JP (HL)` indexes it as `$1C8A + A*4`. Index `$3A` (58) is out of range, so
  `JP (HL)` landed *past* the table, into `$1D72`. The ROM has no bounds check, so a correct run can
  never feed it 53+; ours did.
- Tracing the dispatch byte back: the opcode was read from a *song pointer* that pointed into **code**
  (`$1A01`, `$0066`, `$26AE`, …). Each channel's script pointer is loaded from a per-song pointer table
  (`$1189`: `LD E,(HL) / LD D,(HL+1)`, eleven channels, stride `$27`), whose base is the song struct at
  `song+14`.

### 19.2 Root cause

Those song structs live in the **banked ROM windows** (`$8000-$FFFF`). The bank for each window is
selected with `LD A,bank / IN A,($08..$0B)`. But `Sound::port_in` computed the bank from
`self.z80.port_high`, and `run` moves the executing Z80 out into a local (`mem::replace(&mut self.z80,
Z80::new())`) so the `Z80Bus` callbacks can borrow the board. `self.z80` during `step` is therefore a
fresh dummy whose `port_high` is **always 0**. Every bank select wrote bank 0, so every `$8000-$FFFF`
window read from ROM offset 0 — the reset/boot code — instead of the intended page. Song structs decoded
to code addresses, the interpreter walked code as a script, hit an out-of-range opcode, and wedged in
`$1D72`/`$1DB0`, starving the command queue.

The Z80 already hands the correct high byte in the port argument (`(A<<8)|n` for `IN A,(n)`, `(B<<8)|C`
for `IN r,(C)`), so reading `port >> 8` is correct. The same move-out also made the YM timer status read
see `self.z80.cycles == 0`; it now uses `self.step_clock`.

### 19.3 Fix and what it changes

`port_in` now uses `(port >> 8)` for the bank and `self.step_clock` for the YM status. With real ROMs
the 101-second run now has audio **throughout** (before: only seconds 7-24). At 2,000 frames the loader
`start` counter goes 1 → 9, note-on/note-off 34/7897 → 214/177, and frame 1500's PC histogram returns to
the main loop (`$0130/$0120/$0140`) instead of `$1db0`. The four re-selects the driver issues
(`$1E/$0E/$06/$02`) are exactly the power-on banks, so the fix restores the mapping the driver expects.

A regression test (`a_bank_select_executed_by_the_running_driver_takes_effect`) runs a tiny M1 that does
`LD A,$01 / IN A,($08)` and then reads `$F000`; it fails on the old code and passes on the new one.

## 20. The `$3038` action table, read correctly: ADPCM-B (action 4) is dead code in KOF '98

The command dispatcher at `$0175` maps a command byte to an *action* through the 96-byte table at
`$3038`, indexed by `cmd - $20`:

```
$0175: CP $20 / JR NC,$017C / JP $0D6B      ; cmd < $20 -> the SFX path
$017C: HL = $3038 + (cmd-$20); A = (HL)     ; A = action
$0189: OR A / RET Z                          ; 0 = nothing
$018B: DEC A / JP Z,$0D6B                    ; action 1
$018F: DEC A / JP Z,$01A4                    ; action 2
$0193: DEC A / JP Z,$01D3                    ; action 3
$0197: DEC A / JP Z,$06CD                    ; action 4  <- ADPCM-B segment
$019B: DEC A / JP Z,$0AC0                    ; action 5  <- song loader
$019F: XOR A / LD ($FD18),A / RET            ; action 6+ = reset
```

The table's actual contents (indices `$00-$5F`): **only 0, 2 and 5** — 51 entries are action 2 (the
effects), 7 are action 5 (`$65,$70,$71,$72,$73,$7A,$7F` -> `$0AC0`, the song loader), and 38 are 0.
There is **no action 1, 3 or 4**. So `$06CD` -> `$0700` (the "start an ADPCM-B streaming segment"
routine, which writes YM `$10/$11/$12/$14/$15/$1B` and fills `$FA1D`) is **unreachable in KOF '98**:
the game does not use the driver's ADPCM-B segment path at all. `$FA1D` staying 0 is therefore correct
behaviour, not a missing feature — the BGM is FM (SSG + six FM channels), drums are ADPCM-A, and the
single ADPCM-B channel is simply unused here.

This also corrected two diagnostic labels in `cli.rs`: the summary used to print `act5@$06CD` and
`act4@$0AC0`, which is exactly backwards (`$06CD` is action 4, `$0AC0` is action 5). The earlier notes
that called `$06CD` "act5 = loader" came from that mislabel; the real loader entry is `$0AC0`.
