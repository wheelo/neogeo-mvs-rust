# KOF '98 / '97 reference RAM map (from zengfr/romhack MAME cheat files)

Source: <https://github.com/zengfr/romhack/tree/master/neogeo> — `kof98.xml` and `kof97.xml`
(MAME cheat format, originally from mamecheat.co.uk). They are **not** emulator code; they are
game-state address maps, which is exactly what this crate lacked. Everything below is what the
cheats name, cross-checked against our own disassembly where noted (⟂ = verified in this crate).

## Main CPU (68k) work RAM — A5 = `$108000`

| address | meaning | notes |
|---|---|---|
| `$10A786` | **in match** (non-zero) | cheat gates "Hide Background" on `10A786 != 0` ⟂ our `A5+$2786` |
| `$10A788` | **BG layers**; bit 7 = hide | cheat does `10A788 |= $80` ⟂ our `A5+$2788` |
| `$10A789` | sprite layer enable, low 2 bits | our disasm: upload routine reads `&3` ⟂ |
| `$10A83A` | match **timer** (cheat sets 60) | stays 0 when not in a match ⟂ |
| `$10A83E` | portraits; bit 7 = hide | ⟂ |
| `$10A83F` | secondary match flag (`==0` with in-match) | ⟂ |
| `$10A7EA` | backdrop id | |
| `$10A7F1` | starting stage | |
| `$10A849` | P1 mode (0 advanced / 1 extra) | |
| `$10A84A` | P1 roulette | |
| `$10A84B/4C/4D` | P1 team / rounds lost / (order) | |
| `$10A84E/F/50` | P1 characters A/B/C | |
| `$10A851/2/3` | P1 colours A/B/C | |
| `$10A854/5/6` | P1 fight order | |
| `$10A857/8` | P1 alternate-version bits | |
| `$10A798/9` | beaten-teams bitmask | |
| `$108239` / `$108439` | P1 / P2 energy | |
| `$1082E3` / `$1084E3` … | P1 / P2 power meters | |
| `$10FD82` | MVS (`$80`) / AES (`$00`) | |
| `$D00034` | credits (byte) | in **backup RAM**; AES/home oriented |

Translation to our model: work RAM is `$100000..$1FFFFF`, A5-relative `x` lives at `$108000+x`.

## Sound CPU (Z80) RAM

| address | meaning | notes |
|---|---|---|
| `$FA1D` | song/segment **countdown** | 0 = nothing queued ⟂ (`$0745` routine never entered) |
| `$FA1E` | song/segment **pointer** | set together with `$FA1D` ⟂ |
| `$FA20/22` | segment params | ⟂ |
| `$FD25[]` | NMI **command queue** | `$0066` writes each non-1/3 command here ⟂ |
| `$FD67` | queue index | ⟂ |
| `$FDBA` | "already initialised" flag | ⟂ |
| `$FD89`/`$FD8B` | **BGM/channel 16-bit pointer** | KOF '98 "No BGM" cheat zeroes `$FD89` ⟂ M1 `$2658` dispatcher |
| `$FD8D/8F`, `$FD91/93`, `$FD95/97` | other channel pointers | set by the same `$2658` dispatcher ⟂ |

KOF '97 names the "No Background Music" byte `$FDE0`; **KOF '98 uses `$FD89`** — the earlier
diagnostic in `cli.rs` dumped `$FDDE..$FDF0` (KOF '97's region), which is why it looked inert.

## M1 code map (file offset == Z80 address for `addr < $8000`)

| address | routine |
|---|---|
| `$0066` | NMI: `IN A,($00)`; `1`→`$0DBB`, `3`→`$0DC9`, else queue byte into `$FD25[]` |
| `$0175` | command dispatcher: `cmd≥$20 → $0D6B`, op2 → `$01A4 → JP $10E5`, op3 → `$01D3` |
| `$0745–$0798` | **start an ADPCM-B segment**: writes YM `$12–$15`, fills `$FA1D/$FA1E/$FA20` from an IX descriptor |
| `$0799` | EOS consumer: starts the next segment while `$FA1D != 0` |
| `$25F0–$2680` | six-channel pointer advance + `$2658` dispatcher that writes `$FD89`…`$FD97` |

## What this changed in our investigation

- The "black frame" is **not** a renderer/hang bug: `$10A786` (in match) and `$10A83A` (timer) stay
  **0 through 6000 frames** even after scripted coin+start, while the M1 keeps cycling channel
  pointers (`$FD89` = `0714→00c0→0072`). The game is looping the **attract** sequence; the black
  stretches are transitions within attract, and BGM never queues because a match never starts.
- `backup_locked` is `true` at every sampled frame, so backup-RAM writes (credits/settings) are
  dropped. On MVS the live credit count is not `$D00034` (that is the AES path), so this alone does
  not prove coin is broken — but it is a lead worth checking next.
