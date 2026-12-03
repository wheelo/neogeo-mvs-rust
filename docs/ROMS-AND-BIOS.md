# Do I need ROMs? Yes — and they must be **yours**

This project contains **no** game ROMs, no system ROM (BIOS), no keys, no saves and no trademarked art.
Nothing of that kind is in the repository or anywhere in its history.

## 1. The two things you must supply

| Needed | What | Without it |
|---|---|---|
| **Cartridge ROM** | KOF '98's P/M/S/V/C ROM set | the app says "No usable KOF '98 ROM set" and exits |
| **System ROM (BIOS)** | MVS `sp-s2.sp1` and friends, plus `sfix.sfix`, `sm1.sm1`, `000-lo.lo` | the board cannot execute the cartridge: the window shows the **cartridge-art preview plus the audio self-test**, and the title bar states the reason (`kof98_idle_reason`) |

**The BIOS is not optional**: the MVS starts in the system ROM's reset vector (`$C00402`), runs its
self-tests, and only then hands control to the cartridge.

## 2. Two cartridge layouts, both supported

```
# (a) MAME romset (recommended, original names)
242-p1.p1  242-p2.sp2  242-m1.m1  242-s1.s1
242-v1.v1 ... 242-v4.v4
242-c1.c1 ... 242-c8.c8
000-lo.lo            # the zoom table; also lives in the BIOS set

# (b) Arcade Archives repack (short names)
p1.bin  m1.bin  s1.bin  v1.bin  c1.bin        # sizes checked against the '98 spec
```

The loader recognises both, **verifies sizes and headers**, and names the file it does not like.

## 3. Where the BIOS goes

Three ways, in priority order:

```sh
# 1) environment variable (a directory or a single file)
KOF98_BIOS=/path/to/neogeo dist/macos/kof98-rust.app/Contents/MacOS/kof98-rust /path/to/kof98

# 2) a bios/ folder beside the ROMs — the least effort
/path/to/kof98/bios/sp-s2.sp1
/path/to/kof98/bios/sfix.sfix
/path/to/kof98/bios/sm1.sm1
/path/to/kof98/bios/000-lo.lo

# 3) the app's default location
~/Library/Application Support/kof98-rust/roms/
```

The CLI works the same way:

```sh
portable-kof98 run /path/to/kof98 --bios /path/to/neogeo --instructions 5000000
```

## 4. A full self-check (to prove your files are good)

```sh
portable-kof98 verify /path/to/kof98                 # sizes / headers / decryption
portable-kof98 frame  /path/to/kof98 --out f.png     # cartridge art (no BIOS needed)
portable-kof98 run    /path/to/kof98 --bios /path/to/neogeo --instructions 120000000 \
                      --shot boot.png                # with a BIOS: BIOS self-test / NEO-GEO boot screen
```

If the resulting image looks like `docs/kof97-bios-boot.png` (`MAX 330 MEGA / PRO-GEAR SPEC`), then the ROM,
the BIOS and the board model all agree.

## 5. Legal boundaries (please read)

- Use it only with arcade boards / cartridges / backups **you own**; the legality of ROMs and BIOS images is
  the user's responsibility.
- **Do not** commit ROMs, BIOS images, `*.zip`, or decrypted P ROMs to an issue, a PR or the repository
  (`.gitignore` already blocks the common suffixes).
- This project does not provide, point at, or help obtain any copyrighted data.
- *The King of Fighters* / *Neo Geo* are trademarks of SNK; this project is not affiliated with SNK or
  HAMSTER.
