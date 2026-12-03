//! HD-atlas review: a frame-indexed input script, and the batch checklist `hd-check` writes.
//!
//! The L3 pipeline (see `docs/HD-ATLAS.md`) replaces cartridge tiles with higher-resolution
//! index maps. Two questions have to be answerable without a human watching every frame:
//!
//! * **Does driving the game change which tiles are on screen?** A boot with no input only
//!   exercises the BIOS; a script walks the menus and reaches the match, so the atlas is
//!   reviewed on the frames that actually matter.
//! * **Which tile is responsible when a shape drifts?** Every mismatching pixel is attributed to
//!   the FIX cell covering it (the rest to the sprite layer), so the checklist names the tile to
//!   open in an editor instead of only a frame number.
//!
//! The script format is deliberately small — one line per press, `<frame>` or `<frame>-<end>`:
//!
//! ```text
//! # comment; a line starting with '#' is ignored
//! ## 900 title screen        # a segment label: samples from frame 900 on are grouped under it
//! 8800-8820 start            # hold START for frames 8800..=8820
//! 9000 right
//! 9040 right+a               # several buttons at once
//! 9100 p2:start              # the `p2:` prefix targets player 2
//! ```
//!
//! Frames count VBlanks, the same number `hd-check --frames` walks. Button names are
//! `up down left right a b c d start coin select`; `p1:`/`p2:` select the player (player 1
//! otherwise). Only what a script presses is ever set, so a frame outside every entry is
//! "everything released".

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use crate::bus::{Pad, VRAM_FIX};
use crate::video::fix_tile_pixel;

/// A named frame range in a review script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// First frame this label applies to (1-based, like `--frames`).
    pub start: usize,
    pub name: String,
}

/// One scripted press: a button set held between two frames for one player.
#[derive(Clone, Copy, Debug)]
struct Entry {
    start: usize,
    end: usize,
    pad: Pad,
    player: u8,
}

/// A parsed input script: presses by frame, plus optional segment labels for the checklist.
#[derive(Clone, Debug, Default)]
pub struct InputScript {
    entries: Vec<Entry>,
    segments: Vec<Segment>,
    last_frame: usize,
}

impl InputScript {
    /// Parse the text format described in the module docs. Errors carry the line number.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut script = InputScript::default();
        for (n, raw) in text.lines().enumerate() {
            let line_no = n + 1;
            let line = raw.trim();
            if line.is_empty() || (line.starts_with('#') && !line.starts_with("##")) {
                continue;
            }
            if let Some(rest) = line.strip_prefix("##") {
                let rest = rest.trim();
                let (frame, label) = match rest.split_once(char::is_whitespace) {
                    Some((f, l)) => (f, l.trim()),
                    None => (rest, ""),
                };
                let start = frame.parse::<usize>().map_err(|_| {
                    format!("line {line_no}: '##' needs a frame number, e.g. '## 900 title'")
                })?;
                script.last_frame = script.last_frame.max(start);
                script.segments.push(Segment {
                    start,
                    name: if label.is_empty() {
                        format!("frame {start}")
                    } else {
                        label.to_string()
                    },
                });
                continue;
            }
            let (spec, buttons) = line.split_once(char::is_whitespace).ok_or_else(|| {
                format!(
                    "line {line_no}: expected '<frame>[-<end>] <button>[+<button>...]', got '{line}'"
                )
            })?;
            let (start, end) = match spec.split_once("..").or_else(|| spec.split_once('-')) {
                Some((a, b)) => (parse_frame(a, line_no)?, parse_frame(b, line_no)?),
                None => {
                    let f = parse_frame(spec, line_no)?;
                    (f, f)
                }
            };
            if end < start {
                return Err(format!(
                    "line {line_no}: the range {start}-{end} ends before it starts"
                ));
            }
            let mut pads = [Pad::default(), Pad::default()];
            let mut pressed = [0usize; 2];
            for token in buttons.split(|c: char| c == '+' || c == ',' || c.is_whitespace()) {
                let token = token.trim();
                if token.is_empty() {
                    continue;
                }
                let (token, which) = match token.split_once(':') {
                    Some((who, rest)) => (rest, who),
                    None => (token, ""),
                };
                let player = match which {
                    "" | "1" | "p1" => 0usize,
                    "2" | "p2" => 1usize,
                    other => {
                        return Err(format!(
                            "line {line_no}: '{other}:' is not a player (use p1: or p2:)"
                        ))
                    }
                };
                apply_button(&mut pads[player], token)
                    .map_err(|e| format!("line {line_no}: {e}"))?;
                pressed[player] += 1;
            }
            if pressed.iter().all(|&n| n == 0) {
                return Err(format!("line {line_no}: no buttons given"));
            }
            for (i, pad) in pads.into_iter().enumerate() {
                if pressed[i] > 0 {
                    script.entries.push(Entry {
                        start,
                        end,
                        pad,
                        player: (i + 1) as u8,
                    });
                }
            }
            script.last_frame = script.last_frame.max(end);
        }
        // Hand-written scripts need not list labels in order; `segment_index` relies on it.
        script.segments.sort_by_key(|s| s.start);
        Ok(script)
    }

    pub fn from_path(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read input script {}: {e}", path.display()))?;
        Self::parse(&text)
    }

    /// The two pads for `frame`: every entry covering the frame contributes (so the same frame
    /// can combine, say, `right` and `a` on separate lines).
    pub fn pads(&self, frame: usize) -> (Pad, Pad) {
        let mut p1 = Pad::default();
        let mut p2 = Pad::default();
        for e in &self.entries {
            if frame < e.start || frame > e.end {
                continue;
            }
            let target = if e.player == 2 { &mut p2 } else { &mut p1 };
            merge(target, e.pad);
        }
        (p1, p2)
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Index of the segment the frame falls in: the last label at or before it, or `None` when
    /// the frame is before the first label.
    pub fn segment_index(&self, frame: usize) -> Option<usize> {
        let mut found = None;
        for (i, s) in self.segments.iter().enumerate() {
            if s.start <= frame {
                found = Some(i);
            } else {
                break;
            }
        }
        found
    }

    /// The last frame any entry or label mentions; callers run at least this far.
    pub fn last_frame(&self) -> usize {
        self.last_frame
    }

    pub fn press_count(&self) -> usize {
        self.entries.len()
    }
}

fn parse_frame(text: &str, line_no: usize) -> Result<usize, String> {
    text.trim()
        .parse()
        .map_err(|_| format!("line {line_no}: '{text}' is not a frame number"))
}

fn apply_button(pad: &mut Pad, name: &str) -> Result<(), String> {
    match name {
        "up" => pad.up = true,
        "down" => pad.down = true,
        "left" => pad.left = true,
        "right" => pad.right = true,
        "a" => pad.a = true,
        "b" => pad.b = true,
        "c" => pad.c = true,
        "d" => pad.d = true,
        "start" => pad.start = true,
        "select" => pad.select = true,
        "coin" => pad.coin = true,
        // The front end's "+/-" pair (MODE SELECT on the ACA builds asks for it).
        "plus" => pad.plus = true,
        "minus" => pad.minus = true,
        other => {
            return Err(format!(
                "unknown button '{other}' (use up down left right a b c d start select coin plus minus)"
            ))
        }
    }
    Ok(())
}

fn merge(into: &mut Pad, from: Pad) {
    into.up |= from.up;
    into.down |= from.down;
    into.left |= from.left;
    into.right |= from.right;
    into.a |= from.a;
    into.b |= from.b;
    into.c |= from.c;
    into.d |= from.d;
    into.start |= from.start;
    into.select |= from.select;
    into.plus |= from.plus;
    into.minus |= from.minus;
    into.coin |= from.coin;
}

/// The FIX tile covering native pixel `(x, y)`, when that pixel is opaque in the FIX layer.
///
/// The FIX plane is drawn in front of the sprites, so an opaque FIX pixel is the tile a reviewer
/// has to look at; a transparent one means the mismatch came from the sprite layer.
pub fn fix_tile_at(vram: &[u16], fix_rom: &[u8], x: usize, y: usize) -> Option<usize> {
    let col = x / 8;
    let row = y / 8;
    let word = *vram.get(VRAM_FIX as usize + col * 32 + row)?;
    let tile = (word & 0x0FFF) as usize;
    (fix_tile_pixel(fix_rom, tile, x % 8, y % 8) != 0).then_some(tile)
}

/// One sampled frame's verdict.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub frame: usize,
    /// Index into the report's labels.
    pub segment: usize,
    /// Native pixels whose opacity disagrees between the native and HD renders.
    pub mismatches: usize,
    /// Of those, the ones covered by an opaque FIX tile.
    pub fix_pixels: usize,
    /// Of those, the ones the sprite layer draws.
    pub sprite_pixels: usize,
    /// Native-coordinate bounds `(x0, y0, x1, y1)`, inclusive.
    pub bbox: Option<(usize, usize, usize, usize)>,
    /// FIX tile number -> mismatching pixels, sorted by tile.
    pub fix_tiles: Vec<(usize, usize)>,
}

/// Everything the Markdown checklist needs, kept free of the board so it is testable.
pub struct Report<'a> {
    pub roms: &'a Path,
    pub atlas: &'a Path,
    pub scale: usize,
    pub frames: usize,
    pub stride: usize,
    pub script: Option<&'a Path>,
    /// Segment names; `sample.segment` indexes this list.
    pub labels: &'a [String],
    /// Pixels a sample may disagree by before it counts as drift.
    pub tolerance: usize,
    pub samples: &'a [Sample],
}

impl Report<'_> {
    pub fn over_tolerance(&self) -> usize {
        self.samples
            .iter()
            .filter(|s| s.mismatches > self.tolerance)
            .count()
    }

    pub fn worst(&self) -> Option<&Sample> {
        self.samples.iter().max_by_key(|s| s.mismatches)
    }

    /// The review checklist: metadata, per-segment summary, every sampled frame, and the tiles to
    /// open first.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let seg_count = self.labels.len().max(1);
        let label_of = |i: usize| -> String {
            self.labels
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("segment {i}"))
        };

        let _ = writeln!(out, "# HD atlas review checklist");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "Colour is allowed to change (that is the point of an HD tile); only the **silhouette** is compared."
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "| | |");
        let _ = writeln!(out, "|---|---|");
        let _ = writeln!(out, "| ROM set | `{}` |", self.roms.display());
        let _ = writeln!(
            out,
            "| HD atlas | `{}` (scale {}, {}x{}) |",
            self.atlas.display(),
            self.scale,
            crate::SCREEN_W * self.scale,
            crate::SCREEN_H * self.scale
        );
        let _ = writeln!(
            out,
            "| Input script | {} |",
            match self.script {
                Some(p) => format!("`{}`", p.display()),
                None => "none (the game runs on its own)".to_string(),
            }
        );
        let _ = writeln!(
            out,
            "| Frames | {} run, sampled every {} ({} samples) |",
            self.frames,
            self.stride,
            self.samples.len()
        );
        let _ = writeln!(
            out,
            "| Tolerance | {} mismatching pixels per sample |",
            self.tolerance
        );
        let _ = writeln!(out);

        // Per-segment totals.
        let mut seg_samples = vec![0usize; seg_count];
        let mut seg_over = vec![0usize; seg_count];
        let mut seg_fix = vec![0usize; seg_count];
        let mut seg_sprite = vec![0usize; seg_count];
        let mut seg_worst: Vec<Option<&Sample>> = vec![None; seg_count];
        let mut over_total = 0usize;
        let mut fix_total = 0usize;
        let mut sprite_total = 0usize;
        let mut tiles: BTreeMap<usize, (usize, BTreeSet<usize>)> = BTreeMap::new();
        for s in self.samples {
            let i = s.segment.min(seg_count - 1);
            seg_samples[i] += 1;
            seg_fix[i] += s.fix_pixels;
            seg_sprite[i] += s.sprite_pixels;
            if s.mismatches > self.tolerance {
                seg_over[i] += 1;
                over_total += 1;
            }
            fix_total += s.fix_pixels;
            sprite_total += s.sprite_pixels;
            if seg_worst[i].map_or(true, |w| s.mismatches > w.mismatches) {
                seg_worst[i] = Some(s);
            }
            for &(tile, px) in &s.fix_tiles {
                let entry = tiles.entry(tile).or_default();
                entry.0 += px;
                entry.1.insert(s.frame);
            }
        }

        let _ = writeln!(out, "## Summary");
        let _ = writeln!(out);
        let _ = writeln!(out, "| samples | over tolerance | FIX px | sprite px |");
        let _ = writeln!(out, "|---:|---:|---:|---:|");
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} |",
            self.samples.len(),
            over_total,
            fix_total,
            sprite_total
        );
        let _ = writeln!(out);

        let _ = writeln!(out, "## Segments");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| segment | samples | over | worst frame | worst px | FIX px | sprite px |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---:|");
        for i in 0..seg_count {
            let worst = seg_worst[i].filter(|w| w.mismatches > self.tolerance);
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} |",
                label_of(i),
                seg_samples[i],
                seg_over[i],
                worst
                    .map(|w| w.frame.to_string())
                    .unwrap_or_else(|| "—".into()),
                worst
                    .map(|w| w.mismatches.to_string())
                    .unwrap_or_else(|| "—".into()),
                seg_fix[i],
                seg_sprite[i]
            );
        }
        let _ = writeln!(out);

        // Never dump thousands of rows; keep the head and tail with a marker in between.
        const MAX_ROWS: usize = 400;
        let rows = self.samples.len();
        let (head, tail) = if rows > MAX_ROWS {
            (MAX_ROWS / 2, MAX_ROWS / 2)
        } else {
            (rows, 0)
        };
        let _ = writeln!(out, "## Samples");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| frame | segment | mismatches | FIX | sprite | bbox | FIX tiles |"
        );
        let _ = writeln!(out, "|---:|---|---:|---:|---:|---|---|");
        let write_row = |out: &mut String, s: &Sample| {
            let bbox = s
                .bbox
                .map(|(x0, y0, x1, y1)| format!("({x0},{y0})-({x1},{y1})"))
                .unwrap_or_else(|| "—".into());
            let tiles_col = if s.fix_tiles.is_empty() {
                "—".to_string()
            } else {
                let mut v: Vec<String> = s
                    .fix_tiles
                    .iter()
                    .take(4)
                    .map(|(t, n)| format!("0x{t:03x} ({n})"))
                    .collect();
                if s.fix_tiles.len() > 4 {
                    v.push("…".into());
                }
                v.join(", ")
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} |",
                s.frame,
                label_of(s.segment.min(seg_count - 1)),
                s.mismatches,
                s.fix_pixels,
                s.sprite_pixels,
                bbox,
                tiles_col
            );
        };
        for s in self.samples.iter().take(head) {
            write_row(&mut out, s);
        }
        if tail > 0 {
            let _ = writeln!(out, "| … | | | | | | |");
            for s in self.samples.iter().skip(rows - tail) {
                write_row(&mut out, s);
            }
        }
        let _ = writeln!(out);

        let _ = writeln!(out, "## FIX tiles to review");
        let _ = writeln!(out);
        let mut ranked: Vec<(usize, (usize, BTreeSet<usize>))> = tiles.into_iter().collect();
        ranked.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(&b.0)));
        if ranked.is_empty() {
            let _ = writeln!(out, "None: no FIX-layer pixel changed shape.");
        } else {
            let _ = writeln!(out, "| tile | pixels | frames |");
            let _ = writeln!(out, "|---|---:|---|");
            for (tile, (px, frames)) in ranked.iter().take(32) {
                let shown: Vec<String> = frames.iter().take(8).map(|f| f.to_string()).collect();
                let more = if frames.len() > 8 { ", …" } else { "" };
                let _ = writeln!(out, "| 0x{tile:03x} | {px} | {}{more} |", shown.join(", "));
            }
        }
        let _ = writeln!(out);

        let _ = writeln!(out, "## Verdict");
        let _ = writeln!(out);
        if over_total == 0 {
            let _ = writeln!(
                out,
                "**No silhouette drift** in any sampled frame: the atlas changes colour only, never shape."
            );
        } else {
            let _ = writeln!(
                out,
                "**Review needed**: {over_total} of {} samples changed the silhouette (tolerance {} px).",
                self.samples.len(),
                self.tolerance
            );
            if let Some((tile, (px, frames))) = ranked.first() {
                let _ = writeln!(
                    out,
                    "Open FIX tile `0x{tile:03x}` first: {px} mismatching pixels across {} sampled frame(s).",
                    frames.len()
                );
                let _ = writeln!(
                    out,
                    "Fix that tile, regenerate the atlas, and re-run `hd-check` on this exact script."
                );
            } else {
                let _ = writeln!(
                    out,
                    "No FIX tile is involved: the drift is in the **sprite layer**. Compare those tiles \
                     with `hd-sheet`, regenerate them, and re-run `hd-check` on this exact script."
                );
            }
        }
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "Tile offsets in the `HDT1` container: sprite tile `t` at `t·(16·scale)²`, FIX tile `t` at `sprite_len + t·(8·scale)²` (see `docs/HD-ATLAS.md`)."
        );
        out
    }
}

/// The tile named in the verdict: most mismatching pixels, then lowest number.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_parses_presses_and_segments() {
        let s =
            InputScript::parse("# demo\n## 900 title\n8800-8820 start\n9000 right\n9040 right+a\n")
                .unwrap();
        assert_eq!(s.segments().len(), 1);
        assert_eq!(s.segments()[0].name, "title");
        assert_eq!(s.segment_index(899), None);
        assert_eq!(s.segment_index(900), Some(0));
        assert_eq!(s.last_frame(), 9040);
        assert!(!s.pads(8799).0.start);
        assert!(s.pads(8800).0.start);
        assert!(s.pads(8820).0.start);
        assert!(!s.pads(8821).0.start);
        let (p1, _) = s.pads(9040);
        assert!(p1.right && p1.a && !p1.b);
    }

    #[test]
    fn script_second_player_prefix_and_merging() {
        let s = InputScript::parse("10 p2:start\n10 right\n11 2:a+p1:b\n").unwrap();
        let (p1, p2) = s.pads(10);
        assert!(!p1.start && p2.start);
        assert!(p1.right);
        let (p1, p2) = s.pads(11);
        assert!(p2.a && p1.b && !p2.b && !p1.a);
    }

    #[test]
    fn script_defaults_to_one_frame_and_rejects_bad_input() {
        let s = InputScript::parse("42 coin\n").unwrap();
        assert!(s.pads(42).0.coin);
        assert!(!s.pads(43).0.coin);
        assert!(InputScript::parse("1-2 wobble").is_err());
        assert!(InputScript::parse("5-2 a").is_err());
        assert!(InputScript::parse("5").is_err());
        assert!(InputScript::parse("5 p3:a").is_err());
        assert!(InputScript::parse("## x label").is_err());
    }

    #[test]
    fn segments_are_sorted_even_if_the_file_is_not() {
        let s = InputScript::parse("## 900 late\n## 100 early\n").unwrap();
        assert_eq!(s.segments()[0].name, "early");
        assert_eq!(s.segment_index(99), None);
        assert_eq!(s.segment_index(100), Some(0));
        assert_eq!(s.segment_index(900), Some(1));
    }

    #[test]
    fn fix_tile_at_names_the_text_tile() {
        let mut vram = vec![0u16; VRAM_FIX as usize + 40 * 32];
        let (col, row) = (3usize, 2usize);
        vram[VRAM_FIX as usize + col * 32 + row] = 0x1123; // tile 0x123, palette 1
        let opaque = vec![0xFFu8; 32 * 0x124];
        assert_eq!(
            fix_tile_at(&vram, &opaque, col * 8 + 1, row * 8 + 5),
            Some(0x123)
        );
        // A cell whose decoded pixel is transparent belongs to the sprite layer instead.
        let transparent = vec![0u8; 32 * 0x124];
        assert_eq!(
            fix_tile_at(&vram, &transparent, col * 8 + 1, row * 8 + 5),
            None
        );
        // Out of range is "no tile", never a panic.
        assert_eq!(fix_tile_at(&vram, &opaque, 10_000, 10_000), None);
    }

    #[test]
    fn checklist_lists_drift_and_tiles() {
        let labels = vec!["all frames".to_string()];
        let samples = vec![
            Sample {
                frame: 50,
                segment: 0,
                ..Default::default()
            },
            Sample {
                frame: 100,
                segment: 0,
                mismatches: 12,
                fix_pixels: 8,
                sprite_pixels: 4,
                bbox: Some((16, 32, 40, 64)),
                fix_tiles: vec![(0x123, 8)],
            },
        ];
        let report = Report {
            roms: Path::new("roms"),
            atlas: Path::new("hd.hdat"),
            scale: 4,
            frames: 200,
            stride: 50,
            script: None,
            labels: &labels,
            tolerance: 0,
            samples: &samples,
        };
        let md = report.to_markdown();
        assert!(md.contains("| 100 | all frames | 12 | 8 | 4 |"));
        assert!(md.contains("0x123"));
        assert!(md.contains("**Review needed**"));
        assert_eq!(report.over_tolerance(), 1);
        assert_eq!(report.worst().map(|s| s.frame), Some(100));
    }

    #[test]
    fn checklist_is_clean_when_nothing_drifts() {
        let labels = vec!["boot".to_string()];
        let samples = (1..=3)
            .map(|frame| Sample {
                frame,
                segment: 0,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let report = Report {
            roms: Path::new("roms"),
            atlas: Path::new("hd.hdat"),
            scale: 2,
            frames: 15,
            stride: 5,
            script: Some(Path::new("boot.txt")),
            labels: &labels,
            tolerance: 0,
            samples: &samples,
        };
        let md = report.to_markdown();
        assert!(md.contains("**No silhouette drift**"));
        assert!(md.contains("| boot | 3 | 0 |"));
        assert!(md.contains("None: no FIX-layer pixel changed shape."));
        assert_eq!(report.over_tolerance(), 0);
    }
}
