#!/usr/bin/env python3
"""Envelope comparison of two 48 kHz stereo WAVs (our emulator vs MAME).

No third-party deps (Python 3.13+ removed `audioop`, and numpy may be absent), so the
envelope is a 0.1 s RMS of the left channel computed with a plain list.

    python3 scripts/audio-envelope-compare.py /tmp/mame.wav /tmp/ours.wav

Prints the best envelope correlation (searching +/-25 s of lag), then a per-3 s RMS table
aligned at that lag. That answers "do both runs have audio, and does the loud/quiet shape
line up?" — it cannot be sample-exact: the two emulators use different YM2610 synths.
"""
import sys
import wave
import array
import math


def envelope(path: str):
    w = wave.open(path, "rb")
    n, ch, sr = w.getnframes(), w.getnchannels(), w.getframerate()
    a = array.array("h")
    a.frombytes(w.readframes(n))
    mono = a[0::ch]
    step = max(1, sr // 10)  # 0.1 s
    sq = [v * v for v in mono]
    out = []
    for i in range(0, len(sq) - step + 1, step):
        out.append(math.sqrt(sum(sq[i:i + step]) / step))
    return out


def normalise(x):
    mu = sum(x) / len(x)
    y = [v - mu for v in x]
    sd = math.sqrt(sum(v * v for v in y) / len(y) or 1.0)
    return [v / sd for v in y]


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    m, o = envelope(sys.argv[1]), envelope(sys.argv[2])
    mn, on = normalise(m), normalise(o)
    n = min(len(mn), len(on))
    best_r, best_lag = -2.0, 0
    for lag in range(-250, 251):
        s = c = 0
        for i in range(0, n, 2):
            j = i + lag
            if 0 <= j < n:
                s += mn[i] * on[j]
                c += 1
        if c > n * 0.3:
            r = s / c
            if r > best_r:
                best_r, best_lag = r, lag
    print(f"MAME={sys.argv[1]}  ours={sys.argv[2]}")
    print(f"best envelope correlation r={best_r:.3f} at lag={best_lag} (0.1 s units)")
    print("per-3 s RMS:  sec   mame    ours(+lag)")
    total_sec = n // 10
    for s3 in range(0, total_sec - 2, 3):
        i = s3 * 10
        j = i + best_lag
        mv = sum(m[i:i + 30]) / 30 if i + 30 <= len(m) else 0
        ov = sum(o[j:j + 30]) / 30 if 0 <= j and j + 30 <= len(o) else 0
        print(f"{s3:6d}  {mv:6.0f}  {ov:6.0f}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
