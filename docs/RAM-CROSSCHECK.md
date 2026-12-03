# Cross-checking work RAM against the KOF '97 cheat table

`zengfr/romhack/neogeo` ships MAME cheat tables (`kof97.xml`, `kof98.xml`) that name work-RAM and sound-RAM
addresses. They are a free, independent statement of "what real hardware has at this address", so they can
be used as a consistency check on this board rather than as cheats.

## What the table names (KOF '97)

| Address | Meaning in the table |
|---|---|
| `maincpu.pb@10A83A` | in-match timer (60 at the start of a round) |
| `maincpu.pb@10A849` | P1 mode: `0x00` Advanced, `0x01` Extra |
| `maincpu.pb@10A84B/84C/84D` | P1 selected characters A/B/C (`0x00` Kyo … `0x1F` Shingo) |
| `maincpu.pb@108239` | P1 energy |
| `maincpu.pb@10FD82` | cartridge type: `0x80` Arcade (MVS), `0x00` Home (AES) |
| `audiocpu.pb@FDE0` | "No Background Music": writing `0` mutes BGM, i.e. this byte gates music |

## What this board reports

`portable-kof98 audio … --input <coin/start/plus script>` now prints both:

```
sound RAM $FDDE..$FDF0: [00, 00, …]                      ; all zero
work RAM: 10A83A timer=0x00  10A849 mode=0x01
          10A84B..4D chars=00/00/03  108239 energy=0x00  10FD82 mvsaes=0x80
```

| Check | Result |
|---|---|
| `10FD82 = 0x80` (Arcade/MVS) | ✅ **matches** — an independent confirmation that the system-latch bit telling the BIOS this is a coin-op is modelled the way hardware does it |
| `10A849 = 0x01`, `10A84B..4D = 00/00/03` | ✅ the game is running and writing its own selection state |
| `10A83A = 0x00`, `108239 = 0x00` | ❌ **not in a match** — no round has started |
| `$FDDE-$FDF0` all zero (incl. `$FDE0`) | the driver never set up any music state |

So the honest reading of "no BGM" changed: the sound board is not obviously at fault for a *match* track,
because **this run never reached a match**. The coin/start/plus script gets to the mode-select screens but
not into a round, so "no BGM" is partly expected. The audio that *is* produced (peak 6,144) is the menu /
voice effects.

### Next, in order

1. Drive the game into an actual round (the table even names a stage selector: `10A7EA`), then re-measure:
   if `10A83A` becomes 60 and audio becomes continuous, the sound path is fine and only the *script* was
   wrong. If `10A83A` is 60 and BGM is still silent, the EOS chain (`$0799`) is the culprit after all.
2. Keep `--require-audio` in CI-ish runs: a run that should make noise now fails loudly if it makes none.

## KOF '98

The same table exists for '98 (`kof98.xml`). Its addresses are the ones to use for a KOF '98 cross-check;
the two games share the board but not their work-RAM layout.
