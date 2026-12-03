//! Bringing 320x224 to 4K.
//!
//! The arcade picture is 71,680 pixels. A 4K frame is 8,294,400: a hundredfold increase, and the
//! only interesting question is *how* those extra pixels are made. This module answers that with
//! four filters and one rule that matters more than any of them:
//!
//! **Resampling happens in linear light.** sRGB bytes are not physical intensities; interpolating
//! them directly (what a naive "bicubic upscale" shader does) darkens edges and shifts colour on
//! every gradient — the classic washed-out look. Every filter here converts sRGB -> linear first,
//! resamples, and converts back, so a gradient from black to white stays perceptually even.
//!
//! The filters, in increasing order of what they cost:
//!
//! * [`Filter::Nearest`] — one source pixel per output pixel. Pixel art at its most literal, and
//!   the reference every other filter is judged against.
//! * [`Filter::Bilinear`] — a triangle kernel over the 2x2 neighbourhood. Cheap smoothing; keeps
//!   the arcade's colours but softens its edges.
//! * [`Filter::Lanczos3`] — a windowed sinc over a 6x6 neighbourhood, separable. This is the
//!   "reference quality" resampler: it reconstructs the band-limited signal and keeps both the
//!   sprite silhouettes and the dithering pattern of the original art.
//! * [`Filter::Directional`] — edge-aware. Four bilinear taps whose weights are reduced when the
//!   neighbouring pixels differ in luminance, so interpolation runs *along* an edge instead of
//!   across it. Sprites keep a crisp silhouette at 12x, and the FIX layer's one-pixel strokes do
//!   not turn into grey mush.
//!
//! Every pass is separable, table-driven and spread over the machine's cores
//! ([`thread_count`], overridable with `KOF98_THREADS`), because the target is a 4K *presenter* at
//! 120 Hz: 8.3 ms per frame, not a still image.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::Frame;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Filter {
    Nearest,
    Bilinear,
    Lanczos3,
    Directional,
}

impl Filter {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "nearest" | "point" => Some(Filter::Nearest),
            "bilinear" | "linear" => Some(Filter::Bilinear),
            "lanczos" | "lanczos3" => Some(Filter::Lanczos3),
            "directional" | "edge" | "easu" => Some(Filter::Directional),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Filter::Nearest => "nearest",
            Filter::Bilinear => "bilinear",
            Filter::Lanczos3 => "lanczos3",
            Filter::Directional => "directional",
        }
    }

    pub const ALL: [Filter; 4] = [Filter::Nearest, Filter::Bilinear, Filter::Lanczos3, Filter::Directional];
}

/// How the 10:7 arcade picture is fitted into the output.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    /// Fill the whole output, ignoring the aspect ratio.
    Stretch,
    /// Keep the aspect ratio; leftover space becomes black bars.
    Aspect,
}

#[derive(Clone, Copy, Debug)]
pub struct Scaling {
    pub width: usize,
    pub height: usize,
    pub filter: Filter,
    pub fit: Fit,
}

impl Scaling {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, filter: Filter::Lanczos3, fit: Fit::Aspect }
    }

    /// 3840x2160, which is what "4K" means for a 16:9 display.
    pub fn uhd(filter: Filter) -> Self {
        Self { width: 3840, height: 2160, filter, fit: Fit::Aspect }
    }

    /// The source rectangle that the output maps onto (in output pixels), letterboxed for
    /// [`Fit::Aspect`].
    pub fn destination_rect(&self, src_w: usize, src_h: usize) -> Rect {
        if self.fit == Fit::Stretch {
            return Rect { x: 0, y: 0, w: self.width, h: self.height };
        }
        let out_aspect = self.width as f64 / self.height as f64;
        let src_aspect = src_w as f64 / src_h as f64;
        if out_aspect > src_aspect {
            let h = self.height;
            let w = ((h as f64) * src_aspect).round() as usize;
            Rect { x: (self.width - w) / 2, y: 0, w, h }
        } else {
            let w = self.width;
            let h = ((w as f64) / src_aspect).round() as usize;
            Rect { x: 0, y: (self.height - h) / 2, w, h }
        }
    }

    /// Resample `src` into a fresh frame of `width` x `height`.
    pub fn apply(&self, src: &Frame) -> Frame {
        let rect = self.destination_rect(src.width, src.height);
        let scaled = match self.filter {
            Filter::Nearest => resample_nearest(src, rect.w, rect.h),
            Filter::Bilinear => resample_bilinear(src, rect.w, rect.h),
            Filter::Lanczos3 => resample_lanczos3(src, rect.w, rect.h),
            Filter::Directional => resample_directional(src, rect.w, rect.h),
        };
        if rect.x == 0 && rect.y == 0 && rect.w == self.width && rect.h == self.height {
            return scaled;
        }
        let mut dst = Frame::new(self.width, self.height);
        dst.clear([0, 0, 0, 255]);
        blit(&mut dst, &scaled, rect.x, rect.y);
        dst
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

fn blit(dst: &mut Frame, src: &Frame, ox: usize, oy: usize) {
    for y in 0..src.height {
        let dy = oy + y;
        if dy >= dst.height {
            break;
        }
        let src_row = &src.rgba[y * src.width * 4..(y + 1) * src.width * 4];
        let start = (dy * dst.width + ox) * 4;
        let n = (src.width * 4).min(dst.rgba.len().saturating_sub(start));
        dst.rgba[start..start + n].copy_from_slice(&src_row[..n]);
    }
}

// ---------------------------------------------------------------- threads

/// How many workers the resampler uses: every core the OS reports, capped, overridable with
/// `KOF98_THREADS` at start-up and with [`set_threads`] at run time (which the benchmark and the
/// single-thread equivalence test use).
pub fn thread_count() -> usize {
    let forced = FORCED.load(Ordering::Relaxed);
    if forced > 0 {
        return forced;
    }
    *DEFAULT.get_or_init(|| {
        let from_env = std::env::var("KOF98_THREADS").ok().and_then(|v| v.parse::<usize>().ok());
        let n = from_env
            .unwrap_or_else(|| std::thread::available_parallelism().map(|v| v.get()).unwrap_or(1));
        n.clamp(1, 64)
    })
}

/// Force a worker count (0 restores the default); used by `bench --threads` and by tests.
pub fn set_threads(n: usize) {
    FORCED.store(n, Ordering::Relaxed);
}

static FORCED: AtomicUsize = AtomicUsize::new(0);
static DEFAULT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Fill a row-major `f32` (or any Send) buffer by running `fill(row_index, row)` on every row,
/// split across threads. Rows never overlap, so no locking is involved.
fn par_rows<T: Send>(buf: &mut [T], row_len: usize, fill: impl Fn(usize, &mut [T]) + Sync) {
    assert!(row_len > 0, "row length");
    let rows = buf.len() / row_len;
    if rows == 0 {
        return;
    }
    let threads = thread_count().min(rows);
    if threads <= 1 {
        for (i, row) in buf.chunks_mut(row_len).enumerate() {
            fill(i, row);
        }
        return;
    }
    let chunk_rows = rows.div_ceil(threads);
    let fill = &fill;
    std::thread::scope(|scope| {
        let mut first = 0usize;
        for part in buf.chunks_mut(chunk_rows * row_len) {
            let start = first;
            first += part.len() / row_len;
            scope.spawn(move || {
                for (i, row) in part.chunks_mut(row_len).enumerate() {
                    fill(start + i, row);
                }
            });
        }
    });
}

// ---------------------------------------------------------------- sRGB <-> linear

/// sRGB byte -> linear [0,1], and back. Two tables: exact enough for display work and far cheaper
/// than a `powf` per tap per channel at 4K.
struct Gamma {
    to_linear: [f32; 256],
    from_linear: [u8; 4096],
}

impl Gamma {
    fn new() -> Self {
        let mut to_linear = [0f32; 256];
        for (i, slot) in to_linear.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            *slot = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        }
        let mut from_linear = [0u8; 4096];
        for (i, slot) in from_linear.iter_mut().enumerate() {
            let l = i as f32 / 4095.0;
            let c = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
            *slot = (c * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        Self { to_linear, from_linear }
    }

    #[inline]
    fn linear(&self, byte: u8) -> f32 {
        self.to_linear[byte as usize]
    }

    #[inline]
    fn encode(&self, linear: f32) -> u8 {
        let index = (linear.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize;
        self.from_linear[index]
    }
}

fn linear_buffer(src: &Frame) -> (Vec<f32>, Gamma) {
    let gamma = Gamma::new();
    let mut out = vec![0f32; src.width * src.height * 3];
    par_rows(&mut out, src.width * 3, |y, row| {
        let base = y * src.width * 4;
        for x in 0..src.width {
            let p = base + x * 4;
            row[x * 3] = gamma.linear(src.rgba[p]);
            row[x * 3 + 1] = gamma.linear(src.rgba[p + 1]);
            row[x * 3 + 2] = gamma.linear(src.rgba[p + 2]);
        }
    });
    (out, gamma)
}

// ---------------------------------------------------------------- filters

fn resample_nearest(src: &Frame, dw: usize, dh: usize) -> Frame {
    let mut dst = Frame::new(dw, dh);
    let (sw, sh) = (src.width, src.height);
    // Precompute the column mapping once instead of per pixel.
    let mut cols = vec![0usize; dw];
    for (x, slot) in cols.iter_mut().enumerate() {
        *slot = ((x as f64 * sw as f64 / dw as f64) as usize).min(sw - 1) * 4;
    }
    par_rows(&mut dst.rgba, dw * 4, |y, row| {
        let sy = ((y as f64 * sh as f64 / dh as f64) as usize).min(sh - 1);
        let src_row = &src.rgba[sy * sw * 4..(sy + 1) * sw * 4];
        for x in 0..dw {
            let s = cols[x];
            row[x * 4..x * 4 + 4].copy_from_slice(&src_row[s..s + 4]);
        }
    });
    dst
}

fn resample_bilinear(src: &Frame, dw: usize, dh: usize) -> Frame {
    let (linear, gamma) = linear_buffer(src);
    let (sw, sh) = (src.width, src.height);
    // Column mapping once per frame instead of a float division per pixel per row (6.6 million of
    // them at 4K): index, neighbour index and weight for every output column.
    let mut cols = vec![(0usize, 0usize, 0f32); dw];
    for (x, slot) in cols.iter_mut().enumerate() {
        let fx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).max(0.0);
        let x0 = fx.floor() as usize;
        *slot = (x0 * 3, (x0 + 1).min(sw - 1) * 3, fx - x0 as f32);
    }
    let mut rgba = vec![0u8; dw * dh * 4];
    par_rows(&mut rgba, dw * 4, |y, row| {
        let fy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).max(0.0);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        let r0 = y0 * sw * 3;
        let r1 = y1 * sw * 3;
        for (out, &(ax, bx, wx)) in row.chunks_exact_mut(4).zip(cols.iter()) {
            let a = r0 + ax;
            let b = r0 + bx;
            let c = r1 + ax;
            let d = r1 + bx;
            for ch in 0..3 {
                let top = linear[a + ch] + (linear[b + ch] - linear[a + ch]) * wx;
                let bottom = linear[c + ch] + (linear[d + ch] - linear[c + ch]) * wx;
                out[ch] = gamma.encode(top + (bottom - top) * wy);
            }
            out[3] = 255;
        }
    });
    Frame { width: dw, height: dh, rgba }
}

/// Lanczos-3 weights for one axis: six taps, normalised.
fn lanczos3_taps(src_len: usize, dst_len: usize) -> Vec<([usize; 6], [f32; 6])> {
    let scale = src_len as f64 / dst_len as f64;
    let support = 3.0;
    let mut table = Vec::with_capacity(dst_len);
    for i in 0..dst_len {
        let center = (i as f64 + 0.5) * scale - 0.5;
        let first = (center - support + 0.5).floor() as isize;
        let mut idx = [0usize; 6];
        let mut w = [0f32; 6];
        let mut sum = 0f32;
        for k in 0..6 {
            let s = first + k as isize;
            idx[k] = s.clamp(0, src_len as isize - 1) as usize;
            let x = (s as f64 - center).abs();
            let weight = if x < support { sinc(x) * sinc(x / support) } else { 0.0 } as f32;
            w[k] = weight;
            sum += weight;
        }
        if sum != 0.0 {
            let inv = 1.0 / sum;
            for wv in w.iter_mut() {
                *wv *= inv;
            }
        }
        table.push((idx, w));
    }
    table
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

fn resample_lanczos3(src: &Frame, dw: usize, dh: usize) -> Frame {
    let (linear, gamma) = linear_buffer(src);
    let (sw, sh) = (src.width, src.height);
    let hx = lanczos3_taps(sw, dw);
    // Horizontal pass: sw x sh -> dw x sh, one worker per group of source rows.
    let mut tmp = vec![0f32; dw * sh * 3];
    par_rows(&mut tmp, dw * 3, |y, row| {
        let src_row = y * sw * 3;
        for x in 0..dw {
            let (idx, w) = &hx[x];
            let mut acc0 = 0f32;
            let mut acc1 = 0f32;
            let mut acc2 = 0f32;
            for k in 0..6 {
                let base = src_row + idx[k] * 3;
                let wk = w[k];
                acc0 += linear[base] * wk;
                acc1 += linear[base + 1] * wk;
                acc2 += linear[base + 2] * wk;
            }
            row[x * 3] = acc0;
            row[x * 3 + 1] = acc1;
            row[x * 3 + 2] = acc2;
        }
    });
    // Vertical pass fused with the sRGB encode: six row slices per output row, no full-frame
    // intermediate, so the pass touches 33 MB of output instead of 133 MB.
    let vy = lanczos3_taps(sh, dh);
    let stride = dw * 3;
    let mut rgba = vec![0u8; dw * dh * 4];
    par_rows(&mut rgba, dw * 4, |y, row| {
        let (idx, w) = &vy[y];
        let r: [&[f32]; 6] = [
            &tmp[idx[0] * stride..],
            &tmp[idx[1] * stride..],
            &tmp[idx[2] * stride..],
            &tmp[idx[3] * stride..],
            &tmp[idx[4] * stride..],
            &tmp[idx[5] * stride..],
        ];
        for x in 0..dw {
            let col = x * 3;
            let mut acc0 = 0f32;
            let mut acc1 = 0f32;
            let mut acc2 = 0f32;
            for k in 0..6 {
                let src_row = r[k];
                let wk = w[k];
                acc0 += src_row[col] * wk;
                acc1 += src_row[col + 1] * wk;
                acc2 += src_row[col + 2] * wk;
            }
            row[x * 4] = gamma.encode(acc0);
            row[x * 4 + 1] = gamma.encode(acc1);
            row[x * 4 + 2] = gamma.encode(acc2);
            row[x * 4 + 3] = 255;
        }
    });
    Frame { width: dw, height: dh, rgba }
}

/// Edge-aware 4-tap: bilinear geometry, but each tap is weighted down when it crosses a strong
/// luminance edge, which keeps a sprite's outline from being averaged into the background. The
/// luminance of each tap is computed inline and the sRGB encode is fused, so a tap costs one
/// multiply-add per channel plus one dot product.
fn resample_directional(src: &Frame, dw: usize, dh: usize) -> Frame {
    let (linear, gamma) = linear_buffer(src);
    let sw = src.width;
    let sh = src.height;
    // A source-resolution luminance plane, built once (71,680 floats at the arcade size, so it
    // stays in cache): the edge test then costs four loads instead of four dot products.
    let mut luma_plane = vec![0f32; sw * sh];
    par_rows(&mut luma_plane, sw, |y, row| {
        for x in 0..sw {
            let i = (y * sw + x) * 3;
            row[x] = 0.2126 * linear[i] + 0.7152 * linear[i + 1] + 0.0722 * linear[i + 2];
        }
    });
    // Column mapping once per frame (see resample_bilinear).
    let mut cols = vec![(0usize, 0usize, 0usize, 0usize, 0f32); dw];
    for (x, slot) in cols.iter_mut().enumerate() {
        let fx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).max(0.0);
        let x0 = fx.floor() as usize;
        let x1 = (x0 + 1).min(sw - 1);
        *slot = (x0 * 3, x1 * 3, x0, x1, fx - x0 as f32);
    }
    let mut rgba = vec![0u8; dw * dh * 4];
    par_rows(&mut rgba, dw * 4, |y, row| {
        let fy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).max(0.0);
        let y0 = (fy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f32;
        let wyi = 1.0 - wy;
        let r0 = y0 * sw;
        let r1 = y1 * sw;
        for (out, &(ax, bx, ix0, ix1, wx)) in row.chunks_exact_mut(4).zip(cols.iter()) {
            let wxi = 1.0 - wx;
            let l0 = luma_plane[r0 + ix0];
            let l1 = luma_plane[r0 + ix1];
            let l2 = luma_plane[r1 + ix0];
            let l3 = luma_plane[r1 + ix1];
            // Edge attenuation with a linear falloff, measured against the top-left tap: a tap
            // across a strong edge drops out instead of winning an arbitrarily small share, and
            // no reciprocal (and no mean) is needed per tap.
            const K: f32 = 64.0;
            let e0 = 1.0f32;
            let e1 = (1.0 - (l1 - l0).abs() * K).max(0.0);
            let e2 = (1.0 - (l2 - l0).abs() * K).max(0.0);
            let e3 = (1.0 - (l3 - l0).abs() * K).max(0.0);
            let mut w0 = wxi * wyi * e0;
            let mut w1 = wx * wyi * e1;
            let mut w2 = wxi * wy * e2;
            let mut w3 = wx * wy * e3;
            let mut sum = w0 + w1 + w2 + w3;
            if sum < 1e-6 {
                w0 = wxi * wyi;
                w1 = wx * wyi;
                w2 = wxi * wy;
                w3 = wx * wy;
                sum = 1.0;
            }
            let inv = 1.0 / sum;
            let c0 = r0 * 3 + ax;
            let c1 = r0 * 3 + bx;
            let c2 = r1 * 3 + ax;
            let c3 = r1 * 3 + bx;
            for ch in 0..3 {
                let acc = linear[c0 + ch] * w0
                    + linear[c1 + ch] * w1
                    + linear[c2 + ch] * w2
                    + linear[c3 + ch] * w3;
                out[ch] = gamma.encode(acc * inv);
            }
            out[3] = 255;
        }
    });
    Frame { width: dw, height: dh, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_tone(w: usize, h: usize) -> Frame {
        let mut f = Frame::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { 0 } else { 255 };
                f.put(x, y, [v, v, v, 255]);
            }
        }
        f
    }

    #[test]
    fn nearest_keeps_blocks() {
        let src = two_tone(4, 4);
        let scaled = Scaling { width: 8, height: 8, filter: Filter::Nearest, fit: Fit::Stretch }.apply(&src);
        assert_eq!(scaled.get(0, 0), [0, 0, 0, 255]);
        assert_eq!(scaled.get(4, 0), [255, 255, 255, 255]);
        assert_eq!(scaled.get(3, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn all_filters_keep_the_extremes_and_the_size() {
        let src = two_tone(16, 16);
        for filter in Filter::ALL {
            let out = Scaling { width: 64, height: 64, filter, fit: Fit::Stretch }.apply(&src);
            assert_eq!(out.width, 64);
            assert_eq!(out.height, 64);
            assert!(out.get(0, 32)[0] < 12, "{filter:?} left edge {}", out.get(0, 32)[0]);
            assert!(out.get(63, 32)[0] > 243, "{filter:?} right edge {}", out.get(63, 32)[0]);
        }
    }

    #[test]
    fn linear_light_midpoint_is_brighter_than_byte_average() {
        // A 0 -> 255 step resampled in linear light lands at sRGB 188, not 128.
        let src = two_tone(2, 1);
        let out = Scaling { width: 3, height: 1, filter: Filter::Bilinear, fit: Fit::Stretch }.apply(&src);
        let middle = out.get(1, 0)[0];
        assert!(middle > 150, "middle of a linear-light ramp was {middle}");
    }

    #[test]
    fn uhd_preset_is_4k_and_letterboxes_the_arcade_aspect() {
        let s = Scaling::uhd(Filter::Lanczos3);
        assert_eq!((s.width, s.height), (3840, 2160));
        let rect = s.destination_rect(320, 224);
        assert_eq!(rect.h, 2160);
        assert_eq!(rect.w, (2160.0f64 * 320.0 / 224.0).round() as usize);
        assert!(rect.w < 3840);
        assert_eq!(rect.x, (3840 - rect.w) / 2);
        // The bars are what a 10:7 picture leaves on a 16:9 frame.
        assert!(rect.x > 300 && rect.x < 450, "bars were {} px", rect.x);
    }

    #[test]
    fn lanczos_taps_are_normalised() {
        let taps = lanczos3_taps(320, 3840);
        let (_, w) = taps[100];
        let sum: f32 = w.iter().sum();
        assert!((sum - 1.0).abs() < 1e-4, "weights summed to {sum}");
    }

    #[test]
    fn parallel_and_single_thread_agree() {
        // Same picture, same result: the row split must not change a single byte.
        let src = {
            let mut f = Frame::new(64, 48);
            for y in 0..48 {
                for x in 0..64 {
                    let v = ((x * 4 + y * 3) % 256) as u8;
                    f.put(x, y, [v, v.wrapping_mul(2), v.wrapping_add(9), 255]);
                }
            }
            f
        };
        for filter in Filter::ALL {
            let scaling = Scaling { width: 320, height: 240, filter, fit: Fit::Stretch };
            set_threads(1);
            let serial = scaling.apply(&src);
            set_threads(8);
            let parallel = scaling.apply(&src);
            set_threads(0);
            assert_eq!(serial.rgba, parallel.rgba, "{filter:?} differs between 1 and 8 threads");
        }
    }
}
