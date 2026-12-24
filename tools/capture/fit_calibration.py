#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Fit `Calibration` Rust constants from a Moog Matriarch hardware capture session.

Pure Python 3 standard library (zero external dependencies required).
Reads `session.json` + 16/24/32-bit stereo WAV takes produced by `capture_matriarch.py`
(or bounced from Logic Pro / any DAW) and prints:
  1. Per-stage measurement diagnostics
  2. A ready-to-paste `Calibration` Rust struct for `crates/matriarch-core/src/calibration.rs`

Use `--self-test` to synthesize a hardware session with known non-default ground-truth
analog parameters, run the full fitting pipeline, and verify recovery accuracy.
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
import tempfile
import wave
from pathlib import Path
from typing import Any

# Allow importing `capture_matriarch` when executed from any working directory.
_THIS_DIR = Path(__file__).resolve().parent
if str(_THIS_DIR) not in sys.path:
    sys.path.insert(0, str(_THIS_DIR))

import capture_matriarch as cap  # noqa: E402


# ---------------------------------------------------------------------------
# Pure-Python WAV Reader (16-bit, 24-bit, 32-bit signed PCM)
# ---------------------------------------------------------------------------


def read_wav_stereo(path: Path) -> tuple[list[float], list[float], int]:
    """Read a mono or stereo PCM WAV file and return `(left, right, sample_rate)` in [-1, 1]."""
    with wave.open(str(path), "rb") as wf:
        channels = wf.getnchannels()
        sampwidth = wf.getsampwidth()
        sr = wf.getframerate()
        n_frames = wf.getnframes()
        raw = wf.readframes(n_frames)

    if channels not in (1, 2):
        raise ValueError(f"{path}: expected 1 or 2 channels, got {channels}")

    left = [0.0] * n_frames
    right = [0.0] * n_frames

    if sampwidth == 2:
        fmt = f"<{n_frames * channels}h"
        vals = struct.unpack(fmt, raw)
        inv = 1.0 / 32768.0
        if channels == 1:
            for i in range(n_frames):
                v = vals[i] * inv
                left[i] = v
                right[i] = v
        else:
            for i in range(n_frames):
                left[i] = vals[2 * i] * inv
                right[i] = vals[2 * i + 1] * inv
    elif sampwidth == 3:
        inv = 1.0 / 8_388_608.0
        step = 3 * channels
        for i in range(n_frames):
            off = i * step
            b0, b1, b2 = raw[off], raw[off + 1], raw[off + 2]
            v0 = b0 | (b1 << 8) | (b2 << 16)
            if v0 & 0x800000:
                v0 -= 1 << 24
            lv = v0 * inv
            left[i] = lv
            if channels == 1:
                right[i] = lv
            else:
                b3, b4, b5 = raw[off + 3], raw[off + 4], raw[off + 5]
                v1 = b3 | (b4 << 8) | (b5 << 16)
                if v1 & 0x800000:
                    v1 -= 1 << 24
                right[i] = v1 * inv
    elif sampwidth == 4:
        fmt = f"<{n_frames * channels}i"
        vals = struct.unpack(fmt, raw)
        inv = 1.0 / 2_147_483_648.0
        if channels == 1:
            for i in range(n_frames):
                v = vals[i] * inv
                left[i] = v
                right[i] = v
        else:
            for i in range(n_frames):
                left[i] = vals[2 * i] * inv
                right[i] = vals[2 * i + 1] * inv
    else:
        raise ValueError(f"{path}: unsupported PCM sample width {sampwidth} bytes")

    return left, right, sr


# ---------------------------------------------------------------------------
# Lightweight Pure-Python DSP Primitives
# ---------------------------------------------------------------------------


def slice_window(sig: list[float], sr: int, start_s: float, end_s: float) -> list[float]:
    i0 = max(0, min(len(sig), int(round(start_s * sr))))
    i1 = max(i0, min(len(sig), int(round(end_s * sr))))
    return sig[i0:i1]


def rms(sig: list[float]) -> float:
    if not sig:
        return 0.0
    return math.sqrt(sum(x * x for x in sig) / len(sig))


def peak_abs(sig: list[float]) -> float:
    if not sig:
        return 0.0
    return max(abs(x) for x in sig)


def goertzel_mag(sig: list[float], sr: int, freq_hz: float) -> float:
    """Compute Hann-windowed single-frequency DFT amplitude (normalized to sine peak)."""
    n = len(sig)
    if n < 8 or freq_hz <= 0.0 or freq_hz >= 0.49 * sr:
        return 0.0
    omega = 2.0 * math.pi * freq_hz / sr
    coeff = 2.0 * math.cos(omega)
    s0 = 0.0
    s1 = 0.0
    s2 = 0.0
    w_sum = 0.0
    two_pi_over_n = 2.0 * math.pi / max(1, n - 1)
    for i, x in enumerate(sig):
        w = 0.5 - 0.5 * math.cos(two_pi_over_n * i)
        w_sum += w
        s0 = x * w + coeff * s1 - s2
        s2 = s1
        s1 = s0
    power = s1 * s1 + s2 * s2 - coeff * s1 * s2
    return (2.0 * math.sqrt(max(0.0, power))) / max(1e-12, w_sum)


def estimate_pitch_zc(sig: list[float], sr: int) -> float:
    """Estimate dominant frequency of a clean tone via positive zero-crossings."""
    if len(sig) < 32:
        return 0.0
    crossings: list[float] = []
    prev = sig[0]
    for i in range(1, len(sig)):
        cur = sig[i]
        if prev <= 0.0 and cur > 0.0:
            frac = -prev / max(1e-12, cur - prev)
            crossings.append(i - 1 + frac)
        prev = cur
    if len(crossings) < 3:
        return 0.0
    avg_period = (crossings[-1] - crossings[0]) / (len(crossings) - 1)
    return sr / max(1e-6, avg_period)


def rms_envelope(sig: list[float], sr: int, win_ms: float = 4.0, hop_ms: float = 1.0) -> tuple[list[float], list[float]]:
    """Return `(times_s, env_rms)` sampled every `hop_ms`."""
    win = max(4, int(round(win_ms * 0.001 * sr)))
    hop = max(1, int(round(hop_ms * 0.001 * sr)))
    n = len(sig)
    # Prefix sum of squares for O(N) windowed RMS
    prefix = [0.0] * (n + 1)
    acc = 0.0
    for i, x in enumerate(sig):
        acc += x * x
        prefix[i + 1] = acc

    times: list[float] = []
    vals: list[float] = []
    for start in range(0, max(1, n - win), hop):
        end = min(n, start + win)
        mean_sq = (prefix[end] - prefix[start]) / max(1, end - start)
        times.append((start + 0.5 * (end - start)) / sr)
        vals.append(math.sqrt(max(0.0, mean_sq)))
    return times, vals


def clamp(v: float, lo: float, hi: float) -> float:
    return max(lo, min(hi, v))


# ---------------------------------------------------------------------------
# Stage-by-Stage Calibration Fitters
# ---------------------------------------------------------------------------


def default_calibration() -> dict[str, Any]:
    """Defaults matching `Calibration::matriarch_default()` in calibration.rs."""
    return {
        "osc_drift_cents": [0.0, 1.4, -1.7, 2.3],
        "osc_output_scale": 0.42,
        "noise_output_scale": 0.38,
        "cp3_drive_scale": 3.2,
        "cp3_base_drive": 0.45,
        "cp3_headroom": 0.85,
        "ladder_drive": 1.35,
        "ladder_comp": 0.25,
        "ladder_res_curve": 0.85,
        "ladder_max_res": 1.04,
        "cutoff_min_hz": 20.0,
        "cutoff_max_hz": 18_000.0,
        "cutoff_cv_octaves": 5.0,
        "env_min_s": 0.001,
        "env_max_s": 12.0,
        "env_attack_scale": 1.0,
        "env_decay_scale": 1.0,
        "env_release_scale": 1.0,
        "bbd_lpf_hz": 3_400.0,
        "bbd_mod_depth_ms": 0.35,
        "bbd_mod_rate_hz": 0.42,
        "bbd_feedback_sat": 1.25,
        "bbd_min_ms": 15.0,
        "bbd_max_ms": 680.0,
    }


def _load_take_audio(session_dir: Path, take_meta: dict[str, Any]) -> tuple[list[float], list[float], int] | None:
    wav_rel = take_meta.get("wav_file")
    if not wav_rel:
        return None
    p = session_dir / wav_rel
    if not p.is_file():
        return None
    return read_wav_stereo(p)


def fit_oscillators(
    session_dir: Path,
    takes_by_id: dict[str, dict[str, Any]],
    cal: dict[str, Any],
    diag: dict[str, Any],
) -> None:
    saw_rms = None
    if "osc_saw" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["osc_saw"])
        if audio:
            l, _, sr = audio
            seg = slice_window(l, sr, 1.35, 1.95)  # C3 steady state
            saw_rms = rms(seg)
            # For a full-scale sawtooth, RMS = 1/sqrt(3) = 0.57735; gain = osc_output_scale * 0.5 * cp3_headroom
            est_scale = saw_rms / (0.57735027 * 0.5 * cal["cp3_headroom"])
            cal["osc_output_scale"] = round(clamp(est_scale, 0.15, 0.90), 4)
            diag["osc_saw_c3_rms"] = round(saw_rms, 5)

    if "osc_white_noise" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["osc_white_noise"])
        if audio:
            l, _, sr = audio
            seg = slice_window(l, sr, 0.30, 1.50)
            n_rms = rms(seg)
            if saw_rms and saw_rms > 1e-5:
                ratio = n_rms / saw_rms
                cal["noise_output_scale"] = round(clamp(cal["osc_output_scale"] * ratio, 0.10, 0.90), 4)
            else:
                cal["noise_output_scale"] = round(clamp(n_rms / (0.57735027 * 0.5 * cal["cp3_headroom"]), 0.10, 0.90), 4)
            diag["osc_noise_rms"] = round(n_rms, 5)

    if "osc_unison_drift" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["osc_unison_drift"])
        if audio:
            l, _, sr = audio
            seg = slice_window(l, sr, 0.25, 2.50)
            # Measure amplitude beating depth & modulation rate of 4-osc unison
            _, env = rms_envelope(seg, sr, win_ms=25.0, hop_ms=10.0)
            if len(env) > 10:
                mean_e = sum(env) / len(env)
                # Count envelope local maxima to estimate beating Hz
                peaks = sum(1 for i in range(1, len(env) - 1) if env[i] > env[i - 1] and env[i] >= env[i + 1] and env[i] > mean_e * 1.03)
                dur_s = len(seg) / sr
                beat_hz = max(0.05, peaks / max(0.5, dur_s))
                # At C3 (130.81 Hz), 1 cent ~ 0.0756 Hz -> spread in cents
                spread_cents = clamp(beat_hz / 0.0756 * 0.5, 0.4, 8.0)
                cal["osc_drift_cents"] = [
                    0.0,
                    round(spread_cents * 0.60, 2),
                    round(-spread_cents * 0.75, 2),
                    round(spread_cents * 1.00, 2),
                ]
                diag["osc_unison_beat_hz"] = round(beat_hz, 3)


def fit_cp3_mixer(
    session_dir: Path,
    takes_by_id: dict[str, dict[str, Any]],
    cal: dict[str, Any],
    diag: dict[str, Any],
) -> None:
    cp3_ids = [
        ("cp3_osc1_9oclock", 0.25),
        ("cp3_osc1_12oclock", 0.50),
        ("cp3_osc1_2oclock", 0.67),
        ("cp3_osc1_3oclock", 0.75),
        ("cp3_osc1_5oclock", 1.00),
    ]
    f0 = 440.0 * (2.0 ** ((48 - 69) / 12.0))  # C3 = 130.8128 Hz
    points: list[tuple[float, float, float, float]] = []  # (level, h1, thd, peak)

    for tid, level in cp3_ids:
        if tid not in takes_by_id:
            continue
        audio = _load_take_audio(session_dir, takes_by_id[tid])
        if not audio:
            continue
        l, _, sr = audio
        seg = slice_window(l, sr, 0.35, 1.35)
        h1 = goertzel_mag(seg, sr, f0)
        h2 = goertzel_mag(seg, sr, 2.0 * f0)
        h3 = goertzel_mag(seg, sr, 3.0 * f0)
        h4 = goertzel_mag(seg, sr, 4.0 * f0)
        h5 = goertzel_mag(seg, sr, 5.0 * f0)
        thd = math.sqrt(h2 * h2 + h3 * h3 + h4 * h4 + h5 * h5) / max(1e-9, h1)
        pk = peak_abs(seg)
        points.append((level, h1, thd, pk))

    if len(points) < 2:
        return

    diag["cp3_thd_by_level"] = {f"{lvl:.2f}": round(thd, 4) for lvl, _, thd, _ in points}
    diag["cp3_peak_by_level"] = {f"{lvl:.2f}": round(pk, 4) for lvl, _, _, pk in points}

    # Estimate drive curve from low-level vs max-level THD and saturation ceiling
    # For tanh(u + 0.08 u^2), THD(u) ≈ 0.04*u + 0.08*u^2 for u in [0.1, 2.5].
    # Invert quadratic: 0.08*u^2 + 0.04*u - thd = 0 => u = (-0.04 + sqrt(0.0016 + 0.32*thd)) / 0.16
    def _thd_to_u(thd: float) -> float:
        return (-0.04 + math.sqrt(0.0016 + 0.32 * max(0.0, thd))) / 0.16

    low_lvl, _, low_thd, _ = points[0]
    hi_lvl, _, hi_thd, hi_pk = points[-1]
    scale = max(0.15, cal["osc_output_scale"])
    drive_lo = _thd_to_u(low_thd) / max(0.05, low_lvl * scale)
    drive_hi = _thd_to_u(hi_thd) / max(0.05, hi_lvl * scale)

    drive_scale = clamp((drive_hi - drive_lo) / max(0.1, hi_lvl - low_lvl), 1.0, 6.0)
    base_drive = clamp(drive_lo - low_lvl * drive_scale, 0.15, 1.5)
    # Headroom from saturated ceiling
    headroom = clamp(hi_pk * max(0.5, drive_hi * 0.62), 0.45, 1.25)

    cal["cp3_drive_scale"] = round(drive_scale, 3)
    cal["cp3_base_drive"] = round(base_drive, 3)
    cal["cp3_headroom"] = round(headroom, 3)


def fit_ladder_filter(
    session_dir: Path,
    takes_by_id: dict[str, dict[str, Any]],
    cal: dict[str, Any],
    diag: dict[str, Any],
) -> None:
    # Measure self-oscillation sine first so ladder_max_res is available for bass-drop fitting.
    if "filter_self_osc_sine" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["filter_self_osc_sine"])
        if audio:
            l, _, sr = audio
            windows = [(0.30, 0.90), (1.35, 1.95), (2.40, 3.00), (3.45, 4.05)]
            freqs = [estimate_pitch_zc(slice_window(l, sr, a, b), sr) for a, b in windows]
            amps = [peak_abs(slice_window(l, sr, a, b)) for a, b in windows]
            valid = [f for f in freqs if f > 15.0]
            diag["self_osc_freqs_hz"] = [round(f, 2) for f in freqs]
            if len(valid) >= 2 and valid[0] > 0:
                oct_span = math.log2(valid[-1] / valid[0])
                tracking_ratio = oct_span / max(1.0, float(len(valid) - 1))
                cal["cutoff_cv_octaves"] = round(clamp(5.0 * tracking_ratio, 3.0, 7.0), 3)
            if amps:
                avg_amp = sum(amps) / len(amps)
                cal["ladder_max_res"] = round(clamp(avg_amp / 0.45, 0.98, 1.25), 3)

    res_ids = [
        ("filter_res_9oclock", 0.25),
        ("filter_res_12oclock", 0.50),
        ("filter_res_2oclock", 0.67),
        ("filter_res_3oclock", 0.75),
        ("filter_res_4oclock", 0.88),
    ]
    f_c2 = 440.0 * (2.0 ** ((36 - 69) / 12.0))  # 65.41 Hz
    bass_pts: list[tuple[float, float, float]] = []  # (res_norm, bass_mag, res_peak_mag)

    for tid, res_norm in res_ids:
        if tid not in takes_by_id:
            continue
        audio = _load_take_audio(session_dir, takes_by_id[tid])
        if not audio:
            continue
        l, _, sr = audio
        seg = slice_window(l, sr, 0.30, 1.05)
        bass = goertzel_mag(seg, sr, f_c2)
        res_pk = goertzel_mag(seg, sr, 1000.0)
        bass_pts.append((res_norm, bass, res_pk))

    if len(bass_pts) >= 2:
        diag["ladder_bass_by_res"] = {f"{r:.2f}": round(b, 4) for r, b, _ in bass_pts}
        diag["ladder_peak_by_res"] = {f"{r:.2f}": round(p, 4) for r, _, p in bass_pts}

        # Estimate ladder_res_curve from log-log slope of resonant peak vs knob position
        r0, b0, p0 = bass_pts[0]
        r_hi, _, p_hi = bass_pts[-1]
        if p0 > 1e-5 and p_hi > p0:
            slope = math.log(p_hi / p0) / max(1e-6, math.log(r_hi / r0))
            cal["ladder_res_curve"] = round(clamp(slope / 2.2, 0.45, 1.60), 3)

        # Estimate ladder_comp from low-to-mid resonance passband drop (avoids high-res saturation)
        mid_idx = min(2, len(bass_pts) - 1)
        r1, b1, _ = bass_pts[mid_idx]
        if b0 > 1e-5 and b1 > 1e-5:
            ratio = clamp(b1 / b0, 0.15, 0.99)
            curve = cal["ladder_res_curve"]
            g0 = r0 ** curve
            g1 = r1 ** curve
            denom = ratio * g1 - g0
            if denom > 1e-4:
                k_est = (1.0 - ratio) / denom
                comp_est = 1.0 - k_est / (3.2 * cal["ladder_max_res"])
                cal["ladder_comp"] = round(clamp(comp_est, 0.0, 0.75), 3)

    # Cutoff sweep: measure spectral brightness ratio at start vs end
    if "filter_cutoff_sweep" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["filter_cutoff_sweep"])
        if audio:
            l, _, sr = audio
            start_seg = slice_window(l, sr, 0.25, 0.65)
            end_seg = slice_window(l, sr, 4.10, 4.60)
            lo_s = goertzel_mag(start_seg, sr, 130.8)
            hi_s = goertzel_mag(start_seg, sr, 1000.0)
            lo_e = goertzel_mag(end_seg, sr, 130.8)
            hi_e = goertzel_mag(end_seg, sr, 8000.0)
            # 1-pole rolloff approximation for min/max cutoff bounds
            if lo_s > 1e-6 and hi_s > 1e-8:
                att_s = clamp(hi_s / lo_s, 0.005, 0.95)
                fmin_est = 1000.0 * att_s / math.sqrt(max(1e-6, 1.0 - att_s * att_s))
                cal["cutoff_min_hz"] = round(clamp(fmin_est, 10.0, 80.0), 1)
            if lo_e > 1e-6 and hi_e > 1e-8:
                # Sawtooth natural 8kHz/130Hz harmonic ratio is 130.8/8000 = 0.01635
                norm_att = clamp((hi_e / lo_e) / (130.8 / 8000.0), 0.15, 0.99)
                fmax_est = 8000.0 * norm_att / math.sqrt(max(1e-4, 1.0 - norm_att * norm_att))
                cal["cutoff_max_hz"] = round(clamp(fmax_est, 8_000.0, 22_000.0), 1)
            diag["cutoff_sweep_bounds_hz"] = [cal["cutoff_min_hz"], cal["cutoff_max_hz"]]


def verify_dual_filter(
    session_dir: Path,
    takes_by_id: dict[str, dict[str, Any]],
    diag: dict[str, Any],
) -> None:
    dual_diag: dict[str, Any] = {}
    for tid in ("dual_stereo_lp_lp", "dual_series_hp_lp", "dual_parallel_lp_lp"):
        if tid not in takes_by_id:
            continue
        audio = _load_take_audio(session_dir, takes_by_id[tid])
        if not audio:
            continue
        l, r, sr = audio
        sl = slice_window(l, sr, 0.35, 1.55)
        sr_ch = slice_window(r, sr, 0.35, 1.55)
        diff_rms = rms([a - b for a, b in zip(sl, sr_ch)])
        sum_rms = rms([0.5 * (a + b) for a, b in zip(sl, sr_ch)])
        dual_diag[tid] = {
            "rms_l": round(rms(sl), 4),
            "rms_r": round(rms(sr_ch), 4),
            "stereo_diff_ratio": round(diff_rms / max(1e-9, sum_rms), 4),
        }
    if dual_diag:
        diag["dual_filter"] = dual_diag


def fit_envelopes(
    session_dir: Path,
    takes_by_id: dict[str, dict[str, Any]],
    cal: dict[str, Any],
    diag: dict[str, Any],
) -> None:
    ln9 = math.log(9.0)  # 10% <-> 90% transition = ln(9) * tau_eff
    env_diag: dict[str, float] = {}

    for seg_name in ("attack", "decay", "release"):
        ratios: list[float] = []
        for speed in ("fast", "med", "slow"):
            tid = f"env_{seg_name}_{speed}"
            if tid not in takes_by_id:
                continue
            meta = takes_by_id[tid]
            audio = _load_take_audio(session_dir, meta)
            if not audio:
                continue
            l, _, sr = audio
            nominal_s = float(meta.get("expected_params", {}).get("nominal_s", 0.3))
            notes = meta.get("midi_events", [])
            on_s = float(notes[0]["start_s"]) if notes else 0.15
            dur_s = float(notes[0]["duration_s"]) if notes else 1.0
            off_s = on_s + dur_s

            # Use a 16 ms window (~2 full cycles of C3) for med/slow takes to eliminate osc ripple.
            win_ms = 3.0 if speed == "fast" else 16.0
            times, env = rms_envelope(l, sr, win_ms=win_ms, hop_ms=1.0)
            pk = max(env) if env else 0.0
            if pk < 1e-4:
                continue

            if seg_name == "attack":
                t10 = next((t for t, v in zip(times, env) if t >= on_s and v >= 0.10 * pk), None)
                t90 = next((t for t, v in zip(times, env) if t >= on_s and v >= 0.90 * pk), None)
                if t10 is not None and t90 is not None and t90 > t10:
                    measured_s = (t90 - t10) / (ln9 * 0.45)
                    env_diag[tid] = round(measured_s, 4)
                    if speed == "fast":
                        cal["env_min_s"] = round(clamp(measured_s * 0.5, 0.0005, 0.01), 4)
                    else:
                        ratios.append(measured_s / max(1e-4, nominal_s))
            else:
                # Fit exponential decay directly from 70% -> 20% crossing (avoids onset/window edge bias)
                start_ref = on_s + (0.01 if speed == "fast" else 0.025) if seg_name == "decay" else off_s + 0.01
                ref_vals = [v for t, v in zip(times, env) if start_ref - 0.01 <= t <= start_ref + 0.04]
                ref_pk = max(ref_vals) if ref_vals else pk
                t70 = next((t for t, v in zip(times, env) if t >= start_ref and v <= 0.70 * ref_pk), None)
                t20 = next((t for t, v in zip(times, env) if t >= (t70 or start_ref) and v <= 0.20 * ref_pk), None)
                if t70 is not None and t20 is not None and t20 > t70:
                    measured_s = (t20 - t70) / (math.log(0.70 / 0.20) * 0.45)
                    env_diag[tid] = round(measured_s, 4)
                    if speed != "fast":
                        ratios.append(measured_s / max(1e-4, nominal_s))

        if ratios:
            avg_ratio = sum(ratios) / len(ratios)
            cal[f"env_{seg_name}_scale"] = round(clamp(avg_ratio, 0.25, 4.0), 3)

    if env_diag:
        diag["env_measured_s"] = env_diag


def _find_echo_peaks(sig: list[float], sr: int, min_gap_ms: float = 10.0) -> list[tuple[float, float]]:
    """Detect dry ping and subsequent BBD echo peaks `(time_s, amplitude)`."""
    times, env = rms_envelope(sig, sr, win_ms=6.0, hop_ms=1.0)
    if not env:
        return []
    max_e = max(env)
    if max_e < 1e-4:
        return []
    thresh = max_e * 0.04
    min_gap_s = min_gap_ms * 0.001
    peaks: list[tuple[float, float]] = []
    for i in range(2, len(env) - 2):
        v = env[i]
        if v > thresh and v >= env[i - 1] and v >= env[i - 2] and v > env[i + 1] and v >= env[i + 2]:
            t = times[i]
            if not peaks or (t - peaks[-1][0]) >= min_gap_s:
                peaks.append((t, v))
            elif v > peaks[-1][1]:
                peaks[-1] = (t, v)
    return peaks


def fit_bbd_delay(
    session_dir: Path,
    takes_by_id: dict[str, dict[str, Any]],
    cal: dict[str, Any],
    diag: dict[str, Any],
) -> None:
    bbd_diag: dict[str, Any] = {}

    if "bbd_time_short" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["bbd_time_short"])
        if audio:
            l, _, sr = audio
            peaks = _find_echo_peaks(l, sr, min_gap_ms=8.0)
            if len(peaks) >= 2:
                dt_ms = (peaks[1][0] - peaks[0][0]) * 1000.0
                cal["bbd_min_ms"] = round(clamp(dt_ms, 5.0, 80.0), 1)
                bbd_diag["short_echo_ms"] = round(dt_ms, 2)

    if "bbd_time_long" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["bbd_time_long"])
        if audio:
            l, _, sr = audio
            peaks = _find_echo_peaks(l, sr, min_gap_ms=100.0)
            if len(peaks) >= 2:
                dt_ms = (peaks[1][0] - peaks[0][0]) * 1000.0
                cal["bbd_max_ms"] = round(clamp(dt_ms, 200.0, 1200.0), 1)
                bbd_diag["long_echo_ms"] = round(dt_ms, 2)

    if "bbd_hf_rolloff" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["bbd_hf_rolloff"])
        if audio:
            l, _, sr = audio
            peaks = _find_echo_peaks(l, sr, min_gap_ms=60.0)
            if len(peaks) >= 3:
                # Compare HF (3500 Hz) / LF (523 Hz, C5) ratio between echo 1 and echo 2
                f_lo = 523.25
                f_hi = 3_662.75  # 7th harmonic of C5 / 14th of C4
                ratios: list[float] = []
                for t_pk, _ in peaks[1:4]:
                    seg = slice_window(l, sr, max(0.0, t_pk - 0.012), t_pk + 0.028)
                    mlo = goertzel_mag(seg, sr, f_lo)
                    mhi = goertzel_mag(seg, sr, f_hi)
                    if mlo > 1e-6 and mhi > 1e-8:
                        ratios.append(mhi / mlo)
                if len(ratios) >= 2 and ratios[0] > 1e-6:
                    # Per-repeat 1-pole attenuation at f_hi relative to f_lo
                    att = clamp(ratios[1] / ratios[0], 0.15, 0.98)
                    # |H(f_hi)| / |H(f_lo)| ≈ 1 / sqrt(1 + (f_hi/fc)^2) -> solve for fc
                    fc_est = f_hi / math.sqrt(max(1e-4, (1.0 / (att * att)) - 1.0))
                    cal["bbd_lpf_hz"] = round(clamp(fc_est, 1_000.0, 9_000.0), 1)
                    bbd_diag["hf_rolloff_per_repeat"] = round(att, 4)

    if "bbd_feedback_sat" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["bbd_feedback_sat"])
        if audio:
            l, _, sr = audio
            peaks = _find_echo_peaks(l, sr, min_gap_ms=60.0)
            if len(peaks) >= 4:
                # Saturated feedback compresses early echoes more than late echoes
                r_early = peaks[2][1] / max(1e-6, peaks[1][1])
                r_late = peaks[3][1] / max(1e-6, peaks[2][1])
                comp = clamp(r_late / max(1e-4, r_early), 0.7, 1.5)
                cal["bbd_feedback_sat"] = round(clamp(0.8 + (comp - 0.8) * 1.5, 0.5, 2.5), 3)
                bbd_diag["feedback_ratios"] = [round(r_early, 3), round(r_late, 3)]

    if "bbd_ping_pong" in takes_by_id:
        audio = _load_take_audio(session_dir, takes_by_id["bbd_ping_pong"])
        if audio:
            l, r, sr = audio
            pl = _find_echo_peaks(l, sr, min_gap_ms=60.0)
            pr = _find_echo_peaks(r, sr, min_gap_ms=60.0)
            bbd_diag["ping_pong_peaks_l"] = len(pl)
            bbd_diag["ping_pong_peaks_r"] = len(pr)
            if len(pl) >= 2 and len(pr) >= 2:
                bbd_diag["ping_pong_lr_offset_ms"] = round((pr[1][0] - pl[1][0]) * 1000.0, 1)

    if bbd_diag:
        diag["bbd_delay"] = bbd_diag


# ---------------------------------------------------------------------------
# Full Session Fit & Rust Formatter
# ---------------------------------------------------------------------------


def fit_session(session_dir: Path) -> tuple[dict[str, Any], dict[str, Any]]:
    """Load `session.json` + WAV takes and return `(calibration_dict, diagnostics)`."""
    session_path = session_dir / "session.json"
    if not session_path.is_file():
        raise FileNotFoundError(f"Missing session.json in {session_dir}")

    session = json.loads(session_path.read_text(encoding="utf-8"))
    takes_by_id = {t["id"]: t for t in session.get("takes", [])}

    cal = default_calibration()
    diag: dict[str, Any] = {
        "session_dir": str(session_dir),
        "mode": session.get("mode", "unknown"),
        "takes_found": sum(1 for t in session.get("takes", []) if (session_dir / t["wav_file"]).is_file()),
        "takes_total": len(session.get("takes", [])),
    }

    fit_oscillators(session_dir, takes_by_id, cal, diag)
    fit_cp3_mixer(session_dir, takes_by_id, cal, diag)
    fit_ladder_filter(session_dir, takes_by_id, cal, diag)
    verify_dual_filter(session_dir, takes_by_id, diag)
    fit_envelopes(session_dir, takes_by_id, cal, diag)
    fit_bbd_delay(session_dir, takes_by_id, cal, diag)
    return cal, diag


def _fmt_f32(v: float) -> str:
    s = f"{v:.4f}".rstrip("0")
    if s.endswith("."):
        s += "0"
    return s


def format_rust_calibration(cal: dict[str, Any], fn_name: str = "matriarch_measured") -> str:
    """Render a ready-to-paste `Calibration` Rust constructor for `calibration.rs`."""
    drifts = ", ".join(_fmt_f32(x) for x in cal["osc_drift_cents"])
    return f"""    /// Hardware-measured Moog Matriarch calibration (generated by tools/capture/fit_calibration.py).
    pub const fn {fn_name}() -> Self {{
        Self {{
            osc_drift_cents: [{drifts}],
            osc_output_scale: {_fmt_f32(cal['osc_output_scale'])},
            noise_output_scale: {_fmt_f32(cal['noise_output_scale'])},

            cp3_drive_scale: {_fmt_f32(cal['cp3_drive_scale'])},
            cp3_base_drive: {_fmt_f32(cal['cp3_base_drive'])},
            cp3_headroom: {_fmt_f32(cal['cp3_headroom'])},

            ladder_drive: {_fmt_f32(cal['ladder_drive'])},
            ladder_comp: {_fmt_f32(cal['ladder_comp'])},
            ladder_res_curve: {_fmt_f32(cal['ladder_res_curve'])},
            ladder_max_res: {_fmt_f32(cal['ladder_max_res'])},
            cutoff_min_hz: {_fmt_f32(cal['cutoff_min_hz'])},
            cutoff_max_hz: {_fmt_f32(cal['cutoff_max_hz'])},
            cutoff_cv_octaves: {_fmt_f32(cal['cutoff_cv_octaves'])},

            env_min_s: {_fmt_f32(cal['env_min_s'])},
            env_max_s: {_fmt_f32(cal['env_max_s'])},
            env_attack_scale: {_fmt_f32(cal['env_attack_scale'])},
            env_decay_scale: {_fmt_f32(cal['env_decay_scale'])},
            env_release_scale: {_fmt_f32(cal['env_release_scale'])},

            bbd_lpf_hz: {_fmt_f32(cal['bbd_lpf_hz'])},
            bbd_mod_depth_ms: {_fmt_f32(cal['bbd_mod_depth_ms'])},
            bbd_mod_rate_hz: {_fmt_f32(cal['bbd_mod_rate_hz'])},
            bbd_feedback_sat: {_fmt_f32(cal['bbd_feedback_sat'])},
            bbd_min_ms: {_fmt_f32(cal['bbd_min_ms'])},
            bbd_max_ms: {_fmt_f32(cal['bbd_max_ms'])},
        }}
    }}"""


# ---------------------------------------------------------------------------
# Self-Test with Synthetic Hardware Captures
# ---------------------------------------------------------------------------


def run_self_test() -> int:
    """Synthesize a session with custom ground-truth parameters and verify the fitter."""
    truth = default_calibration()
    truth.update(
        {
            "osc_output_scale": 0.48,
            "noise_output_scale": 0.34,
            "ladder_comp": 0.32,
            "ladder_res_curve": 0.92,
            "ladder_max_res": 1.08,
            "env_attack_scale": 1.25,
            "env_decay_scale": 0.85,
            "env_release_scale": 1.15,
            "bbd_min_ms": 22.0,
            "bbd_max_ms": 620.0,
            "bbd_lpf_hz": 2_900.0,
        }
    )

    takes = cap.build_take_plan()
    with tempfile.TemporaryDirectory(prefix="matriarch-selftest-") as tmp:
        out_dir = Path(tmp)
        recorded = []
        for take in takes:
            left, right = cap.render_synthetic_take(take, sample_rate=cap.SAMPLE_RATE_DEFAULT, truth=truth)
            wav_rel = f"takes/{take.id}.wav"
            peak_db, rms_db = cap.write_wav_24bit_stereo(out_dir / wav_rel, left, right, cap.SAMPLE_RATE_DEFAULT)
            recorded.append(
                {
                    "id": take.id,
                    "stage": take.stage,
                    "title": take.title,
                    "panel_setup": take.panel_setup,
                    "duration_s": take.duration_s,
                    "wav_file": wav_rel,
                    "midi_events": [
                        {"start_s": n.start_s, "duration_s": n.duration_s, "note": n.note, "velocity": n.velocity}
                        for n in take.notes
                    ],
                    "expected_params": take.expected_params,
                    "captured": True,
                    "peak_dbfs": peak_db,
                    "rms_dbfs": rms_db,
                }
            )
        (out_dir / "session.json").write_text(
            json.dumps(
                {
                    "schema_version": cap.SCHEMA_VERSION,
                    "mode": "self_test",
                    "sample_rate": cap.SAMPLE_RATE_DEFAULT,
                    "bit_depth": cap.BIT_DEPTH,
                    "channels": cap.CHANNELS,
                    "takes": recorded,
                },
                indent=2,
            ),
            encoding="utf-8",
        )

        fitted, diag = fit_session(out_dir)

    checks: list[tuple[str, float, float, float]] = [
        ("osc_output_scale", fitted["osc_output_scale"], truth["osc_output_scale"], 0.08),
        ("noise_output_scale", fitted["noise_output_scale"], truth["noise_output_scale"], 0.08),
        ("ladder_comp", fitted["ladder_comp"], truth["ladder_comp"], 0.15),
        ("ladder_res_curve", fitted["ladder_res_curve"], truth["ladder_res_curve"], 0.20),
        ("ladder_max_res", fitted["ladder_max_res"], truth["ladder_max_res"], 0.10),
        ("env_attack_scale", fitted["env_attack_scale"], truth["env_attack_scale"], 0.12),
        ("env_decay_scale", fitted["env_decay_scale"], truth["env_decay_scale"], 0.12),
        ("env_release_scale", fitted["env_release_scale"], truth["env_release_scale"], 0.12),
        ("bbd_min_ms", fitted["bbd_min_ms"], truth["bbd_min_ms"], 4.0),
        ("bbd_max_ms", fitted["bbd_max_ms"], truth["bbd_max_ms"], 10.0),
        ("bbd_lpf_hz", fitted["bbd_lpf_hz"], truth["bbd_lpf_hz"], 900.0),
    ]

    failures = []
    print("=== Matriarch Calibration Fitter Self-Test ===")
    for name, got, want, tol in checks:
        ok = math.isfinite(got) and abs(got - want) <= tol
        status = "OK" if ok else "FAIL"
        print(f"  [{status:4s}] {name:20s} fitted={got:8.4f}  truth={want:8.4f}  tol=+/-{tol}")
        if not ok:
            failures.append(name)

    dual = diag.get("dual_filter", {})
    if dual.get("dual_series_hp_lp", {}).get("stereo_diff_ratio", 1.0) > 0.01:
        failures.append("dual_series_hp_lp stereo_diff_ratio")
    if dual.get("dual_stereo_lp_lp", {}).get("stereo_diff_ratio", 0.0) < 0.05:
        failures.append("dual_stereo_lp_lp stereo_diff_ratio")

    print("\n--- Ready-to-paste Rust Calibration struct (self-test output) ---")
    print(format_rust_calibration(fitted))

    if failures:
        sys.stderr.write(f"\nSELF-TEST FAILED ({len(failures)} checks): {', '.join(failures)}\n")
        return 1

    print(f"\nSELF-TEST PASSED ({len(checks)}/{len(checks)} parameter checks + dual-filter checks OK)")
    return 0


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Fit Oscairn Matriarch Calibration Rust constants from a hardware capture session."
    )
    p.add_argument(
        "session_dir",
        type=Path,
        nargs="?",
        default=None,
        help="Path to captured session directory containing session.json and takes/*.wav.",
    )
    p.add_argument(
        "--self-test",
        action="store_true",
        help="Run end-to-end self-test on synthetic 48 kHz 24-bit captures.",
    )
    p.add_argument(
        "--fn-name",
        type=str,
        default="matriarch_measured",
        help="Rust constructor name for the printed Calibration struct (default: matriarch_measured).",
    )
    p.add_argument(
        "--json",
        action="store_true",
        help="Also print fitted parameters and diagnostics as JSON.",
    )
    p.add_argument(
        "--out-rust",
        type=Path,
        default=None,
        help="Optional path to write the generated Rust snippet.",
    )
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        return run_self_test()

    if args.session_dir is None:
        sys.stderr.write("Error: provide a session_dir or pass --self-test.\n")
        return 2

    cal, diag = fit_session(args.session_dir)
    rust_snippet = format_rust_calibration(cal, fn_name=args.fn_name)

    print(f"=== Fitted Matriarch Calibration ({diag['takes_found']}/{diag['takes_total']} WAV takes) ===")
    if args.json:
        print(json.dumps({"calibration": cal, "diagnostics": diag}, indent=2))
    else:
        for k, v in diag.items():
            if k not in ("session_dir", "mode", "takes_found", "takes_total"):
                print(f"  {k}: {v}")

    print("\n--- Paste into crates/matriarch-core/src/calibration.rs ---")
    print(rust_snippet)

    if args.out_rust is not None:
        args.out_rust.write_text(rust_snippet + "\n", encoding="utf-8")
        print(f"\nWrote Rust snippet to {args.out_rust}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
