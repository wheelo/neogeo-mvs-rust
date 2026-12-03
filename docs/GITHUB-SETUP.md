# GitHub repository checklist

Work through this list on the repository's web page after the first push. Each item says *why* it matters.

## 1. Basics

| Where | What |
|---|---|
| Description | `A Neo Geo MVS board model written from scratch in Rust — native macOS/iOS 4K at the arcade's 59.19 Hz, CPU and GPU paths cross-checked. Ships no game data.` |
| Website | Leave empty, or point at the documentation index in the README |
| Topics | `neogeo` `mvs` `kof98` `emulator` `rust` `metal` `4k` `macos` `ios` |

Topics decide whether anyone finds the repository: `neogeo`/`mvs` are the domain words, `rust`/`metal`/`4k`
the technology words. Keep both kinds.

## 2. License

- `LICENSE` (MIT) is at the repository root, so GitHub shows **MIT license** in the sidebar.
- `Cargo.toml` must agree: `license = "MIT"`. (It used to say `MIT OR Apache-2.0` with no Apache text —
  an inconsistency reviewers do notice.)

## 3. First release

```sh
git tag -a v0.1.0 -m "first public cut"
git push --tags
```

Then write three things in the release: **what this is**, **what it supports** (macOS 14+ / iOS 17+,
4K/120), and **what it does not contain** (no ROMs, no BIOS, no saves). Ship source archives only — do
not attach a `.app`, so nobody assumes game data is inside.

## 4. Branch protection (`main`)

- *Require a pull request before merging* (at least one review).
- *Require status checks* → select `ci / test` (see `.github/workflows/ci.yml`).
- *Do not allow force pushes*.

Every bug in this project carries an address-level record, so "a PR must bring evidence" is worth enforcing
(see `CONTRIBUTING.md`).

## 5. Safety / compliance

- **Never share ROMs or BIOS images** in Releases, the Wiki or Discussions: that is the most common reason
  repositories of this kind get taken down.
- Optionally enable *Settings → Moderation → Interaction limits*.
- Optionally add `SECURITY.md` saying "please do not attach game data to an issue".

## 6. Social preview (optional, worth it)

*Settings → General → Social preview*: upload `docs/compare-nearest-vs-lanczos3.png`. The side-by-side is
the fastest way to show that "4K" here is not a stretch.

## 7. Relationship to the other repository

`portable-kof98` is the board; `portable-kof97` depends on it. **Publish this one first and tag `v0.1.0`**,
otherwise the '97 repository cannot resolve its git dependency (details in `PUBLISHING.md`). Link the two
from each README.
