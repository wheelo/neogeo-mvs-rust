# From 320×224 to 3840×2160

How an arcade raster becomes a 4K picture without looking like stretched pixel art, and why each
step is there. Every number below is produced by `src/upscale.rs`; `cargo test` checks the ones
that can be asserted.

---

## 1. What the arcade actually produced

The MVS video chip (LSPC2-A2) has a **320×224** visible raster at 59.19 Hz. KOF '98 draws into it
with two layers:

* **FIX** — a 40×32 plane of 8×8, 4-bit-per-pixel tiles. Always frontmost. Every piece of text,
  the life bars, the combo counter.
* **sprites** — 16×16 4bpp tiles grouped into rectangles of up to 4×4 tiles, with per-sprite
  position, horizontal/vertical flip, palette and per-axis zoom.

Palettes are **16 entries per bank, 5 bits per channel** (`0x0GBR`), so the hardware can show
32×32×32 = 32,768 colours. Two consequences that shape everything downstream:

1. The art is **indexed**, not RGB. A 4K pipeline must not blur across palette boundaries without
   knowing it, or a two-colour sprite outline turns into a four-colour halo.
2. Sprite and tile edges are **hard by construction**: pixel *n* is entirely one palette entry,
   pixel *n+1* entirely another. Any resampler will ring at those steps; the question is only
   whether the ringing is visible and whether it moves when the camera scrolls.

**Total information**: 320 × 224 = **71,680 pixels**.

## 2. What 4K asks for

3840 × 2160 = **8,294,400 pixels** — 115.7× more. Writing `P(x,y)` for the output and `S(u,v)` for
the source:

```
u = (x + 0.5) · 320/3840 − 0.5      v = (y + 0.5) · 224/2160 − 0.5
```

The `+0.5 / −0.5` is not cosmetic: it samples at *pixel centres*. Without it the whole picture
shifts half a pixel, which at 12× is six output pixels of drift and a permanently soft left edge.

`320/3840 = 1/12` and `224/2160 ≈ 0.1037`, so the horizontal magnification is exactly **12×** and
the vertical is **9.64×**. Any implementation that assumes a single integer scale is wrong
vertically — this is why the resampler is written in floating point from the start.

## 3. Why linear light is mandatory

sRGB is an encoding, not a quantity. The transfer function is:

```
linear = c/12.92                       for c ≤ 0.04045
linear = ((c + 0.055)/1.055)^2.4        otherwise
```

So sRGB byte 128 is **0.2159** of white, not 0.5. Three consequences:

* **Averaging bytes darkens.** The byte-average of black (0) and white (255) is 128, which is 22%
  of white — a visibly dark grey line where the eye expects a halfway edge. Bilinear and Lanczos
  do this on every edge.
* **Colour shifts.** Because the curve applies per channel, mixing red and green in sRGB produces a
  different hue than mixing them in light.
* **Banding.** Steps in a dark gradient are amplified by the curve, so quantising in sRGB and then
  displaying produces visible bands in shadows that the original art did not have.

`Gamma` in `src/upscale.rs` builds a 256-entry sRGB→linear table and a 4096-entry linear→sRGB
table. Resampling runs on `f32` linear values; only the final write goes back through the table.
The test `linear_light_midpoint_is_brighter_than_byte_average` asserts the ramp midpoint lands above
150 (it is 188) — the single number that separates this pipeline from a naive one.

## 4. The four filters

### 4.1 Nearest

```
S(floor(u), floor(v))
```

1:1 with the arcade. Every source pixel becomes a 12×10 block. This is the honest baseline: at 4K
it is exactly what the cabinet looked like, with no invented information.

### 4.2 Bilinear

Weights `(1−fx)(1−fy), fx(1−fy), (1−fx)fy, fx·fy` over the 2×2 neighbourhood, in linear light.
Cheap, and it removes the stair-stepping — but it is a low-pass filter, so one-pixel details (the
FIX layer's strokes, sprite outlines) lose about half their contrast.

### 4.3 Lanczos-3

A windowed sinc with a = 3:

```
L(x) = sinc(x) · sinc(x/3)        for |x| < 3, 0 otherwise
sinc(x) = sin(πx)/(πx)
```

Six taps per axis, normalised (the sum is 1 within 1e-4, asserted in
`lanczos_taps_are_normalised`). Applied separably: horizontal into a 3840×224 intermediate, then
vertical into 3840×2160. That is 6 + 6 = 12 multiply-adds per output pixel instead of 36.

Two properties matter for pixel art:

* **It reconstructs instead of smearing.** A hard edge becomes a short, symmetric ringing that
  reads as a crisp line rather than a gradient. Sprite outlines stay outlines.
* **It preserves dithering.** The original art uses ordered dithering in some backgrounds; a
  triangle filter averages that into flat colour, Lanczos keeps the pattern legible.

Ringing is real: a single white pixel on black will show faint negative lobes. At 12× that is
preferable to a 12-pixel grey smear, which is what bilinear produces.

### 4.4 Directional (edge-aware)

Four taps with bilinear geometry, but each tap is attenuated when it differs in luminance from the
neighbourhood mean:

```
w_k = bilinear_k · 1 / (1 + 64·|luma_k − mean_luma|)
```

Normalised, then applied in linear light. Along an edge, all four taps have similar luminance and
the weights collapse back to bilinear; across an edge, the far taps are suppressed and the
interpolation effectively runs along the contour. This is the cheap, honest cousin of
edge-directed / EASU-style upscalers: it keeps a sprite silhouette crisp at 12× without inventing
texture, and it does not require a gradient pass or a compute shader.

It is the default for gameplay, while `lanczos3` remains the reference for still comparisons.

## 5. Fitting 10:7 into 16:9

320/224 = **1.4286**; 3840/2160 = **1.7778**. Scaling to the full 16:9 frame would stretch every
character 24% wider. Instead:

```
height = 2160
width  = round(2160 · 320/224) = 3086
x      = (3840 − 3086)/2       = 377
```

So a 4K frame is **3086×2160 of picture plus 377-pixel bars on each side** — asserted in
`uhd_preset_is_4k_and_letterboxes_the_arcade_aspect`. Stretch and crop are available
(`--stretch`), but the default never distorts the art.

> **Why not just render at 4K?** The game's raster is fixed by the hardware; the LSPC has no
> concept of resolution. Upscaling is the only correct way to fill a 4K panel, which is exactly why
> the filter choice — not the render size — is the thing that decides how good it looks.

## 6. Cost

Measured on an Apple-silicon laptop, release build, single-threaded, including PNG encoding of the
3840×2160 result:

| Step | Time |
|---|---|
| 256×64 native → 4K `lanczos3`, with PNG write | ≈ 0.38 s |
| 320×320 native → 4K `lanczos3`, with PNG write | ≈ 0.38 s |
| 4K frame, resample only (no I/O) | tens of milliseconds |

The separable, table-driven design is why: the weight tables are computed once per axis
(3840 + 2160 entries), and the inner loop is a fixed 6-tap dot product per channel.

For a window presenter the same filters move to Metal/Vulkan/wgpu as fragment shaders and the CPU
path stays behind as the reference the shaders are tested against — the usual arrangement that
keeps a "looks right" claim checkable.

## 7. What is deliberately missing

* **No sharpening pass.** Unsharp masking on 12× block edges produces halos that are worse than the
  softness it removes.
* **No neural upscaling.** For indexed 320×224 art there is no ground truth for "what the artist
  would have drawn at 4K"; a network inventing detail changes the artwork.
* **No CRT simulation by default.** Scanlines and phosphor masks are a taste, not an upgrade. If
  they are added later they belong behind a flag, applied *after* the linear-light upscale.
