# Contributing

Thanks for looking. Three rules matter more than anything else here.

## 1. Never commit game data

This repository ships **no** ROMs, BIOS images, keys, saves, or extracted art. That is not a
formality: it is the reason the project can exist in the open.

- Do not attach ROMs/BIOS/`.zip`/`.d2s` to an issue or PR, not even as a "small sample".
- Do not paste large hex dumps of game data in a bug report. Cite an **address** instead
  (`$3C6704`, `main+0x419c`) — that is what the existing entries in `README.md` do.
- `.gitignore` already blocks the common suffixes; the reviewer will also check `git status`.

## 2. Every claim needs evidence

A change that says "fixed the black screen" is not reviewable. Write down **which address, register
or instruction** was wrong, and how you saw it. Acceptable evidence:

- a unit test that fails before and passes after (preferred; `cargo test --offline`),
- a `selftest` / `verify` line that changed,
- a boot log line (`board read 0x…`, `stopped after N instructions`, `display_control=0x…`),
- two screenshots that differ (they are cheap: `KOF98_SHOT_AT=<seconds>`).

If you cannot produce evidence, say so explicitly in the PR description.

## 3. Keep the two paths in step

The CPU renderer (`src/upscale.rs`) and the GPU filters (`gpu/filters.metal`) are meant to agree.
If you touch one, check the other, and say in the PR whether `selftest` still passes.

## Development

```sh
cargo test --offline          # 90 tests, no network, no dependencies
cargo build --release --offline
app/macos/build.sh            # produces dist/macos/kof98-rust.app
```

Code style: `rustfmt` defaults; comments explain *why* (usually a hardware behaviour or a bug that
was there before), not *what*. Keep the "zero dependencies" property — it is a feature.

## Reporting bugs

Include: what you ran, the board's log line(s), your ROM set's origin (MAME set / ACA repack — do not
attach it), and the macOS version. For picture problems, a `KOF98_SHOT` capture plus the exact
seconds is ideal.
