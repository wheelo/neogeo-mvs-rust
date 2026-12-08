# Publishing: splitting into two GitHub repositories

Goal: `portable-kof98` and `portable-kof97` live in **separate repositories**, and each builds on its own.

## 1. The constraint that shapes everything

`portable-kof97/Cargo.toml` depends on the board crate. In a development tree that is a path:

```toml
[dependencies]
portable-kof98 = { path = "../portable-kof98" }
```

After splitting, that path does not exist. The public repository uses a **git dependency with a tag**
instead:

```toml
[dependencies]
portable-kof98 = { git = "https://github.com/<you>/portable-kof98", tag = "v0.1.0" }
```

`portable-kof97` ships `tools/use-git-dependency.sh` to perform exactly that rewrite:

```sh
tools/use-git-dependency.sh https://github.com/<you>/portable-kof98 v0.1.0
```

## 2. Push order (the board first)

```sh
# ---- repository 1: the board ----
cd portable-kof98
git init -b main
git add .
git commit -m "portable-kof98: readable MVS board model + 4K pipeline"
git remote add origin git@github.com:<you>/portable-kof98.git
git tag -a v0.1.0 -m "first public cut"       # the '97 git dependency needs this tag
git push -u origin main --tags

# ---- repository 2: the '97 cartridge ----
cd ../portable-kof97
tools/use-git-dependency.sh https://github.com/<you>/portable-kof98 v0.1.0
cargo build --release                          # confirms the dependency resolves
git init -b main
git add .
git commit -m "portable-kof97: KOF '97 on the shared board"
git remote add origin git@github.com:<you>/portable-kof97.git
git push -u origin main
```

## 3. Check before you push (`.gitignore` covers these, verify anyway)

```sh
git status --short          # must not list ROMs / BIOS / zips / target / dist
git ls-files | grep -Ei '\.(zip|bin|p1|p2|c[0-9]|v[0-9]|m1|s1)$' && echo "game data found — stop"
du -sh .git                 # should be a few MB
```

**Never commit**: `*.zip`, `.roms-local/`, BIOS images (`sp-s2.sp1`, …), your own `out/*.png`
screenshots, `*.hdat` (HD atlases), `*.wav`.

## 4. Suggested repository metadata

| Item | portable-kof98 | portable-kof97 |
|---|---|---|
| Name | `portable-kof98` | `portable-kof97` |
| Description | `A readable Neo Geo MVS board model in Rust, with a native macOS/iOS 4K presentation pipeline. Ships no game data.` | `The King of Fighters '97 on a readable Rust MVS board model — native macOS 4K, no game data included.` |
| Topics | `neogeo` `mvs` `kof98` `emulator` `rust` `metal` `4k` `macos` `ios` | `neogeo` `mvs` `kof97` `emulator` `rust` `metal` `4k` `macos` |
| Language | Rust / Objective-C / Metal | Rust / Objective-C |
| License | MIT | MIT |

## 5. Three gates before publishing

```sh
cargo test --offline            # 105 tests in the board repo
cargo build --release --offline
app/macos/build.sh              # produces the .app (do not commit dist/)
```

## 6. Known pitfalls

- **`Cargo.lock`** is ignored (the convention for libraries). If you want reproducible app builds, delete
  that line from `.gitignore`, commit the lock file, and keep both repositories consistent.
- **The '97 app links the board's staticlib.** `app/macos/build.sh` finds it from a sibling checkout when
  one exists, otherwise from cargo's own git checkout; it builds it into `target/kof98-dep` so the artifact
  is always local.
- **The bundle identifier decides the cartridge**: `org.portablekof97.rust` prefers '97, anything else '98.
  The two apps therefore never share saves, settings or logs.
