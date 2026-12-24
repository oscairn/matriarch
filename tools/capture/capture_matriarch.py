#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Portable Moog Matriarch Hardware Capture & Stimulus Script.

Runs on any macOS, Linux, or Windows laptop connected to a physical Moog Matriarch
via USB MIDI and a stereo audio interface (no host DAW or studio rig required).

Modes:
  1. Live capture (default):
       Requires optional `sounddevice` and `mido` + `python-rtmidi` packages.
       Walks interactively through all 6 calibration stages, plays exact MIDI
       stimuli to the Matriarch, and records 48 kHz 24-bit stereo WAV takes +
       `session.json`.
  2. Dry-run (`--dry-run`):
       Zero external dependencies; never opens MIDI or audio devices.
       Generates synthetic 48 kHz 24-bit stereo WAV takes + `session.json` so
       you can preview the full workflow and test `fit_calibration.py` end-to-end.
  3. DAW / Logic Pro MIDI export (`--export-midi`):
       Zero external dependencies; never opens MIDI or audio devices.
       Exports a Standard MIDI File (`.mid`) with Marker meta-events at every
       take (120 BPM, 4/4) plus a `session.json` template so you can play the
       stimulus from Logic Pro (or any DAW) and bounce the 48 kHz 24-bit WAVs.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as dt
import json
import math
import os
import struct
import sys
import time
import wave
from pathlib import Path
from typing import Any

SAMPLE_RATE_DEFAULT = 48_000
BIT_DEPTH = 24
CHANNELS = 2
SCHEMA_VERSION = 1

STAGES = (
    "osc_waveforms",
    "cp3_mixer",
    "ladder_filter",
    "dual_filter",
    "envelopes",
    "bbd_delay",
)


@dataclasses.dataclass(frozen=True)
class MidiNote:
    """Single MIDI note event relative to take start."""

    start_s: float
    duration_s: float
    note: int
    velocity: int = 100


@dataclasses.dataclass(frozen=True)
class TakeSpec:
    """Definition of one hardware measurement take."""

    id: str
    stage: str
    title: str
    panel_setup: str
    notes: tuple[MidiNote, ...]
    duration_s: float
    expected_params: dict[str, Any] = dataclasses.field(default_factory=dict)


def build_take_plan() -> list[TakeSpec]:
    """Return the complete ordered list of 6-stage Matriarch calibration takes."""
    four_octaves = (
        MidiNote(0.15, 0.85, 36, 100),  # C2
        MidiNote(1.20, 0.85, 48, 100),  # C3
        MidiNote(2.25, 0.85, 60, 100),  # C4
        MidiNote(3.30, 0.85, 72, 100),  # C5
    )
    two_octaves_low = (
        MidiNote(0.15, 1.00, 36, 100),  # C2
        MidiNote(1.35, 1.00, 48, 100),  # C3
    )

    takes: list[TakeSpec] = [
        # --- Stage 1: Oscillator Waveforms & Unison Drift ---
        TakeSpec(
            id="osc_triangle",
            stage="osc_waveforms",
            title="Osc 1 Triangle (C2-C5)",
            panel_setup=(
                "Init patch: Mono (1-Voice), Filter Cutoff 5 o'clock (fully open), "
                "Resonance 7 o'clock (0), Delay Mix 0, Amp EG A=0 D=0 S=max R=0. "
                "Mixer: Osc 1 = 12 o'clock, Osc 2/3/4/Noise = 0. Osc 1 Wave = Triangle."
            ),
            notes=four_octaves,
            duration_s=4.4,
            expected_params={"waveform": "triangle", "osc_level_norm": 0.5},
        ),
        TakeSpec(
            id="osc_saw",
            stage="osc_waveforms",
            title="Osc 1 Sawtooth (C2-C5)",
            panel_setup="Same init patch. Set Osc 1 Wave = Sawtooth.",
            notes=four_octaves,
            duration_s=4.4,
            expected_params={"waveform": "saw", "osc_level_norm": 0.5},
        ),
        TakeSpec(
            id="osc_ramp",
            stage="osc_waveforms",
            title="Osc 1 Ramp / Reverse Saw (C2-C5)",
            panel_setup="Same init patch. Set Osc 1 Wave = Ramp (reverse saw).",
            notes=four_octaves,
            duration_s=4.4,
            expected_params={"waveform": "ramp", "osc_level_norm": 0.5},
        ),
        TakeSpec(
            id="osc_square",
            stage="osc_waveforms",
            title="Osc 1 Square (C2-C5)",
            panel_setup="Same init patch. Set Osc 1 Wave = Square (PW centered).",
            notes=four_octaves,
            duration_s=4.4,
            expected_params={"waveform": "square", "osc_level_norm": 0.5},
        ),
        TakeSpec(
            id="osc_unison_drift",
            stage="osc_waveforms",
            title="Osc 1-4 Unison Analog Drift (C3)",
            panel_setup=(
                "Set Osc 1-4 all to Sawtooth, tuned to unison, Mixer Osc 1-4 all at 10 o'clock."
            ),
            notes=(MidiNote(0.15, 2.50, 48, 100),),
            duration_s=2.8,
            expected_params={"waveform": "saw", "unison_count": 4},
        ),
        TakeSpec(
            id="osc_white_noise",
            stage="osc_waveforms",
            title="White Noise Output Reference",
            panel_setup="Mixer: Osc 1-4 = 0, Noise = 12 o'clock. Filter wide open.",
            notes=(MidiNote(0.15, 1.50, 48, 100),),
            duration_s=1.8,
            expected_params={"source": "noise", "noise_level_norm": 0.5},
        ),
        # --- Stage 2: CP3 Mixer Overdrive Curve ---
        TakeSpec(
            id="cp3_osc1_9oclock",
            stage="cp3_mixer",
            title="CP3 Mixer: Osc 1 at 9 o'clock",
            panel_setup=(
                "Osc 1 = Triangle, Osc 2/3/4/Noise = 0, Filter wide open, Res = 0, Delay Mix = 0. "
                "Set Mixer Osc 1 = 9 o'clock (~25%)."
            ),
            notes=(MidiNote(0.15, 1.40, 48, 100),),
            duration_s=1.7,
            expected_params={"clock": "9", "level_norm": 0.25},
        ),
        TakeSpec(
            id="cp3_osc1_12oclock",
            stage="cp3_mixer",
            title="CP3 Mixer: Osc 1 at 12 o'clock (noon)",
            panel_setup="Turn Mixer Osc 1 to 12 o'clock (~50%).",
            notes=(MidiNote(0.15, 1.40, 48, 100),),
            duration_s=1.7,
            expected_params={"clock": "12", "level_norm": 0.50},
        ),
        TakeSpec(
            id="cp3_osc1_2oclock",
            stage="cp3_mixer",
            title="CP3 Mixer: Osc 1 at 2 o'clock",
            panel_setup="Turn Mixer Osc 1 to 2 o'clock (~67%).",
            notes=(MidiNote(0.15, 1.40, 48, 100),),
            duration_s=1.7,
            expected_params={"clock": "2", "level_norm": 0.67},
        ),
        TakeSpec(
            id="cp3_osc1_3oclock",
            stage="cp3_mixer",
            title="CP3 Mixer: Osc 1 at 3 o'clock",
            panel_setup="Turn Mixer Osc 1 to 3 o'clock (~75%).",
            notes=(MidiNote(0.15, 1.40, 48, 100),),
            duration_s=1.7,
            expected_params={"clock": "3", "level_norm": 0.75},
        ),
        TakeSpec(
            id="cp3_osc1_5oclock",
            stage="cp3_mixer",
            title="CP3 Mixer: Osc 1 at 5 o'clock (max)",
            panel_setup="Turn Mixer Osc 1 to 5 o'clock (100% max).",
            notes=(MidiNote(0.15, 1.40, 48, 100),),
            duration_s=1.7,
            expected_params={"clock": "5", "level_norm": 1.00},
        ),
        # --- Stage 3: Ladder Filter Cutoff & Self-Oscillation Resonance ---
        TakeSpec(
            id="filter_res_9oclock",
            stage="ladder_filter",
            title="Ladder Filter: Resonance 9 o'clock",
            panel_setup=(
                "Osc 1 = Sawtooth at 12 o'clock, Mode = Stereo LP/LP, Spacing = 12 o'clock (0), "
                "Cutoff = 12 o'clock (~1 kHz), Filter Env Amt = 0, KB Track = 0. "
                "Set Resonance 1 & 2 = 9 o'clock (~25%)."
            ),
            notes=two_octaves_low,
            duration_s=2.6,
            expected_params={"clock": "9", "res_norm": 0.25},
        ),
        TakeSpec(
            id="filter_res_12oclock",
            stage="ladder_filter",
            title="Ladder Filter: Resonance 12 o'clock",
            panel_setup="Set Resonance 1 & 2 = 12 o'clock (~50%).",
            notes=two_octaves_low,
            duration_s=2.6,
            expected_params={"clock": "12", "res_norm": 0.50},
        ),
        TakeSpec(
            id="filter_res_2oclock",
            stage="ladder_filter",
            title="Ladder Filter: Resonance 2 o'clock",
            panel_setup="Set Resonance 1 & 2 = 2 o'clock (~67%).",
            notes=two_octaves_low,
            duration_s=2.6,
            expected_params={"clock": "2", "res_norm": 0.67},
        ),
        TakeSpec(
            id="filter_res_3oclock",
            stage="ladder_filter",
            title="Ladder Filter: Resonance 3 o'clock",
            panel_setup="Set Resonance 1 & 2 = 3 o'clock (~75%).",
            notes=two_octaves_low,
            duration_s=2.6,
            expected_params={"clock": "3", "res_norm": 0.75},
        ),
        TakeSpec(
            id="filter_res_4oclock",
            stage="ladder_filter",
            title="Ladder Filter: Resonance 4 o'clock",
            panel_setup="Set Resonance 1 & 2 = 4 o'clock (~88%, onset of self-oscillation).",
            notes=two_octaves_low,
            duration_s=2.6,
            expected_params={"clock": "4", "res_norm": 0.88},
        ),
        TakeSpec(
            id="filter_cutoff_sweep",
            stage="ladder_filter",
            title="Ladder Filter: Slow Cutoff Sweep (min -> max)",
            panel_setup=(
                "Set Resonance 1 & 2 = 12 o'clock, Cutoff = 7 o'clock (min). "
                "During the 5-second note, smoothly sweep Cutoff from 7 o'clock to 5 o'clock."
            ),
            notes=(MidiNote(0.15, 4.60, 36, 100),),
            duration_s=5.0,
            expected_params={"sweep": "min_to_max"},
        ),
        TakeSpec(
            id="filter_self_osc_sine",
            stage="ladder_filter",
            title="Ladder Filter: Pure Self-Oscillation Sine (C2-C5)",
            panel_setup=(
                "Mixer: ALL Osc 1-4 & Noise = 0. Resonance 1 & 2 = 5 o'clock (full self-osc), "
                "KB Track = 1:1 (full), Cutoff = 12 o'clock."
            ),
            notes=four_octaves,
            duration_s=4.4,
            expected_params={"self_osc": True, "res_norm": 1.0},
        ),
        # --- Stage 4: Dual Filter Modes ---
        TakeSpec(
            id="dual_stereo_lp_lp",
            stage="dual_filter",
            title="Dual Filter: Stereo LP/LP (Spacing +2 o'clock)",
            panel_setup=(
                "Osc 1 = Sawtooth at 12 o'clock, Cutoff = 11 o'clock (~500 Hz), "
                "Spacing = 2 o'clock (+12 to +24 st), Resonance 1 & 2 = 12 o'clock, Delay Mix = 0. "
                "Filter Mode switch = STEREO LP/LP."
            ),
            notes=(MidiNote(0.15, 1.60, 48, 100),),
            duration_s=1.9,
            expected_params={"routing": "stereo_lp_lp"},
        ),
        TakeSpec(
            id="dual_series_hp_lp",
            stage="dual_filter",
            title="Dual Filter: Series HP/LP",
            panel_setup="Same settings. Switch Filter Mode = SERIES HP/LP.",
            notes=(MidiNote(0.15, 1.60, 48, 100),),
            duration_s=1.9,
            expected_params={"routing": "series_hp_lp"},
        ),
        TakeSpec(
            id="dual_parallel_lp_lp",
            stage="dual_filter",
            title="Dual Filter: Parallel LP/LP",
            panel_setup="Same settings. Switch Filter Mode = PARALLEL LP/LP.",
            notes=(MidiNote(0.15, 1.60, 48, 100),),
            duration_s=1.9,
            expected_params={"routing": "parallel_lp_lp"},
        ),
        # --- Stage 5: Envelope Attack / Decay / Release Curves ---
        TakeSpec(
            id="env_attack_fast",
            stage="envelopes",
            title="Amp EG Attack: Fast (7 o'clock)",
            panel_setup=(
                "Osc 1 = Sawtooth at 12 o'clock, Filter wide open, Res = 0, Delay Mix = 0. "
                "Amp EG: A = 7 o'clock (min), D = 7 o'clock, S = 5 o'clock (max), R = 7 o'clock."
            ),
            notes=(MidiNote(0.15, 0.80, 48, 100),),
            duration_s=1.2,
            expected_params={"segment": "attack", "speed": "fast", "nominal_s": 0.002},
        ),
        TakeSpec(
            id="env_attack_med",
            stage="envelopes",
            title="Amp EG Attack: Medium (12 o'clock)",
            panel_setup="Amp EG: A = 12 o'clock, D = 7 o'clock, S = 5 o'clock, R = 7 o'clock.",
            notes=(MidiNote(0.15, 1.80, 48, 100),),
            duration_s=2.2,
            expected_params={"segment": "attack", "speed": "med", "nominal_s": 0.35},
        ),
        TakeSpec(
            id="env_attack_slow",
            stage="envelopes",
            title="Amp EG Attack: Slow (3 o'clock)",
            panel_setup="Amp EG: A = 3 o'clock, D = 7 o'clock, S = 5 o'clock, R = 7 o'clock.",
            notes=(MidiNote(0.15, 3.60, 48, 100),),
            duration_s=4.0,
            expected_params={"segment": "attack", "speed": "slow", "nominal_s": 2.20},
        ),
        TakeSpec(
            id="env_decay_fast",
            stage="envelopes",
            title="Amp EG Decay: Fast (9 o'clock)",
            panel_setup="Amp EG: A = 7 o'clock, D = 9 o'clock, S = 7 o'clock (0), R = 7 o'clock.",
            notes=(MidiNote(0.15, 1.00, 48, 100),),
            duration_s=1.3,
            expected_params={"segment": "decay", "speed": "fast", "nominal_s": 0.06},
        ),
        TakeSpec(
            id="env_decay_med",
            stage="envelopes",
            title="Amp EG Decay: Medium (12 o'clock)",
            panel_setup="Amp EG: A = 7 o'clock, D = 12 o'clock, S = 7 o'clock (0), R = 7 o'clock.",
            notes=(MidiNote(0.15, 2.20, 48, 100),),
            duration_s=2.5,
            expected_params={"segment": "decay", "speed": "med", "nominal_s": 0.45},
        ),
        TakeSpec(
            id="env_decay_slow",
            stage="envelopes",
            title="Amp EG Decay: Slow (3 o'clock)",
            panel_setup="Amp EG: A = 7 o'clock, D = 3 o'clock, S = 7 o'clock (0), R = 7 o'clock.",
            notes=(MidiNote(0.15, 3.80, 48, 100),),
            duration_s=4.2,
            expected_params={"segment": "decay", "speed": "slow", "nominal_s": 2.40},
        ),
        TakeSpec(
            id="env_release_fast",
            stage="envelopes",
            title="Amp EG Release: Fast (9 o'clock)",
            panel_setup="Amp EG: A = 7 o'clock, D = 7 o'clock, S = 5 o'clock (max), R = 9 o'clock.",
            notes=(MidiNote(0.15, 0.35, 48, 100),),
            duration_s=1.4,
            expected_params={"segment": "release", "speed": "fast", "nominal_s": 0.06},
        ),
        TakeSpec(
            id="env_release_med",
            stage="envelopes",
            title="Amp EG Release: Medium (12 o'clock)",
            panel_setup="Amp EG: A = 7 o'clock, D = 7 o'clock, S = 5 o'clock (max), R = 12 o'clock.",
            notes=(MidiNote(0.15, 0.35, 48, 100),),
            duration_s=2.6,
            expected_params={"segment": "release", "speed": "med", "nominal_s": 0.45},
        ),
        TakeSpec(
            id="env_release_slow",
            stage="envelopes",
            title="Amp EG Release: Slow (3 o'clock)",
            panel_setup="Amp EG: A = 7 o'clock, D = 7 o'clock, S = 5 o'clock (max), R = 3 o'clock.",
            notes=(MidiNote(0.15, 0.35, 48, 100),),
            duration_s=4.4,
            expected_params={"segment": "release", "speed": "slow", "nominal_s": 2.40},
        ),
        # --- Stage 6: Stereo Analog BBD Delay ---
        TakeSpec(
            id="bbd_time_short",
            stage="bbd_delay",
            title="BBD Delay: Short Time (7 o'clock min)",
            panel_setup=(
                "Short percussive ping: Osc 1 = Triangle at 12 o'clock, Filter wide open, "
                "Amp EG A=0 D=9 o'clock (~40ms) S=0 R=9 o'clock. "
                "Delay: Stereo mode, Mix = 12 o'clock (50%), Feedback = 2 o'clock (~65%), "
                "Spacing = 12 o'clock (0), Time = 7 o'clock (min)."
            ),
            notes=(MidiNote(0.15, 0.06, 60, 110),),
            duration_s=1.4,
            expected_params={"bbd_test": "time_short", "ping_pong": False},
        ),
        TakeSpec(
            id="bbd_time_med",
            stage="bbd_delay",
            title="BBD Delay: Medium Time (12 o'clock)",
            panel_setup="Same ping patch. Set Delay Time = 12 o'clock.",
            notes=(MidiNote(0.15, 0.06, 60, 110),),
            duration_s=2.6,
            expected_params={"bbd_test": "time_med", "ping_pong": False},
        ),
        TakeSpec(
            id="bbd_time_long",
            stage="bbd_delay",
            title="BBD Delay: Long Time (5 o'clock max)",
            panel_setup="Same ping patch. Set Delay Time = 5 o'clock (max).",
            notes=(MidiNote(0.15, 0.06, 60, 110),),
            duration_s=4.0,
            expected_params={"bbd_test": "time_long", "ping_pong": False},
        ),
        TakeSpec(
            id="bbd_feedback_sat",
            stage="bbd_delay",
            title="BBD Delay: Feedback Saturation (4 o'clock)",
            panel_setup="Set Delay Time = 11 o'clock (~180 ms), Feedback = 4 o'clock (high saturation).",
            notes=(MidiNote(0.15, 0.06, 60, 110),),
            duration_s=3.2,
            expected_params={"bbd_test": "feedback_sat", "ping_pong": False},
        ),
        TakeSpec(
            id="bbd_hf_rolloff",
            stage="bbd_delay",
            title="BBD Delay: HF Rolloff per Repeat (Sawtooth)",
            panel_setup=(
                "Switch Osc 1 = Sawtooth (bright harmonics). Delay Time = 12 o'clock (~200 ms), "
                "Feedback = 2 o'clock, Stereo mode."
            ),
            notes=(MidiNote(0.15, 0.06, 60, 110),),
            duration_s=2.6,
            expected_params={"bbd_test": "hf_rolloff", "ping_pong": False},
        ),
        TakeSpec(
            id="bbd_ping_pong",
            stage="bbd_delay",
            title="BBD Delay: Stereo Ping-Pong",
            panel_setup=(
                "Osc 1 = Triangle. Delay Mode = PING-PONG, Time = 12 o'clock (~200 ms), "
                "Spacing = 12 o'clock, Feedback = 2 o'clock, Mix = 12 o'clock."
            ),
            notes=(MidiNote(0.15, 0.06, 60, 110),),
            duration_s=2.6,
            expected_params={"bbd_test": "ping_pong", "ping_pong": True},
        ),
    ]
    return takes


# ---------------------------------------------------------------------------
# 24-bit Stereo WAV Writer (pure Python stdlib)
# ---------------------------------------------------------------------------


def write_wav_24bit_stereo(
    path: Path,
    left: list[float],
    right: list[float],
    sample_rate: int = SAMPLE_RATE_DEFAULT,
) -> tuple[float, float]:
    """Write floating-point [-1.0, 1.0] stereo samples as 24-bit PCM WAV.

    Returns `(peak_dbfs, rms_dbfs)`.
    """
    n = min(len(left), len(right))
    scale = 8_388_607.0  # 2^23 - 1
    buf = bytearray(n * 6)
    peak = 0.0
    sum_sq = 0.0

    for i in range(n):
        l_val = left[i]
        r_val = right[i]
        al = abs(l_val)
        ar = abs(r_val)
        if al > peak:
            peak = al
        if ar > peak:
            peak = ar
        sum_sq += l_val * l_val + r_val * r_val

        li = int(max(-1.0, min(1.0, l_val)) * scale)
        ri = int(max(-1.0, min(1.0, r_val)) * scale)
        if li < 0:
            li += 1 << 24
        if ri < 0:
            ri += 1 << 24

        off = i * 6
        buf[off] = li & 0xFF
        buf[off + 1] = (li >> 8) & 0xFF
        buf[off + 2] = (li >> 16) & 0xFF
        buf[off + 3] = ri & 0xFF
        buf[off + 4] = (ri >> 8) & 0xFF
        buf[off + 5] = (ri >> 16) & 0xFF

    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(CHANNELS)
        wf.setsampwidth(3)  # 24-bit
        wf.setframerate(sample_rate)
        wf.writeframes(bytes(buf))

    rms = math.sqrt(sum_sq / max(1, 2 * n))
    peak_dbfs = 20.0 * math.log10(max(peak, 1e-12))
    rms_dbfs = 20.0 * math.log10(max(rms, 1e-12))
    return round(peak_dbfs, 2), round(rms_dbfs, 2)


# ---------------------------------------------------------------------------
# Pure-Python Standard MIDI File (.mid) Exporter for Logic Pro / DAWs
# ---------------------------------------------------------------------------


def _encode_vlq(value: int) -> bytes:
    """Encode an unsigned integer as a MIDI variable-length quantity."""
    if value < 0:
        value = 0
    out = [value & 0x7F]
    value >>= 7
    while value:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.reverse()
    return bytes(out)


def export_stimulus_midi(
    takes: list[TakeSpec],
    midi_path: Path,
    channel: int = 1,
    bpm: int = 120,
    gap_beats: int = 16,
) -> list[dict[str, Any]]:
    """Export all takes into a single Type-0 Standard MIDI File with Markers.

    Returns a list of marker cue records (`take_id`, `start_s`, `duration_s`, `bar`)
    so the user can bounce per-take or slice a continuous Logic Pro recording.
    """
    ppq = 480
    ch = max(0, min(15, channel - 1))
    us_per_beat = int(round(60_000_000 / bpm))
    sec_per_beat = 60.0 / bpm

    # Collect (tick, priority, raw_bytes) so simultaneous events sort cleanly.
    events: list[tuple[int, int, bytes]] = []
    # Track name & tempo meta-events at tick 0
    track_name = b"Moog Matriarch Calibration Stimulus"
    events.append((0, 0, b"\xFF\x03" + _encode_vlq(len(track_name)) + track_name))
    events.append((0, 1, b"\xFF\x51\x03" + us_per_beat.to_bytes(3, "big")))
    # 4/4 time signature
    events.append((0, 2, b"\xFF\x58\x04\x04\x02\x18\x08"))

    cursor_beats = 4  # start at bar 2 (1-bar count-in)
    cues: list[dict[str, Any]] = []

    for take in takes:
        start_tick = int(round(cursor_beats * ppq))
        start_s = cursor_beats * sec_per_beat
        bar_num = (cursor_beats // 4) + 1

        marker_text = f"{take.id}: {take.title}".encode("ascii", errors="replace")
        setup_text = take.panel_setup.encode("ascii", errors="replace")
        events.append((start_tick, 3, b"\xFF\x06" + _encode_vlq(len(marker_text)) + marker_text))
        events.append((start_tick, 4, b"\xFF\x01" + _encode_vlq(len(setup_text)) + setup_text))

        for n in take.notes:
            on_tick = start_tick + int(round((n.start_s / sec_per_beat) * ppq))
            off_tick = start_tick + int(round(((n.start_s + n.duration_s) / sec_per_beat) * ppq))
            events.append((on_tick, 10, bytes([0x90 | ch, n.note & 0x7F, n.velocity & 0x7F])))
            events.append((off_tick, 9, bytes([0x80 | ch, n.note & 0x7F, 0])))

        cues.append(
            {
                "take_id": take.id,
                "stage": take.stage,
                "title": take.title,
                "bar": bar_num,
                "start_s": round(start_s, 3),
                "duration_s": take.duration_s,
            }
        )

        # Advance cursor to next bar boundary + gap_beats for comfortable knob turns.
        take_beats = int(math.ceil(take.duration_s / sec_per_beat))
        aligned_beats = ((take_beats + 3) // 4) * 4
        cursor_beats += aligned_beats + gap_beats

    events.sort(key=lambda e: (e[0], e[1]))
    track_data = bytearray()
    last_tick = 0
    for tick, _, raw in events:
        delta = max(0, tick - last_tick)
        track_data.extend(_encode_vlq(delta))
        track_data.extend(raw)
        last_tick = tick
    # End of track
    track_data.extend(b"\x00\xFF\x2F\x00")

    midi_path.parent.mkdir(parents=True, exist_ok=True)
    header = b"MThd" + struct.pack(">IHhh", 6, 0, 1, ppq)
    track_chunk = b"MTrk" + struct.pack(">I", len(track_data)) + bytes(track_data)
    midi_path.write_bytes(header + track_chunk)
    return cues


# ---------------------------------------------------------------------------
# Synthetic Dry-Run Renderer (allows testing full pipeline with zero hardware)
# ---------------------------------------------------------------------------


def _midi_to_hz(note: int) -> float:
    return 440.0 * (2.0 ** ((note - 69) / 12.0))


def _render_waveform(kind: str, phase: float) -> float:
    p = phase - math.floor(phase)
    if kind == "triangle":
        return 4.0 * abs(p - 0.5) - 1.0
    if kind == "saw":
        return 2.0 * p - 1.0
    if kind == "ramp":
        return 1.0 - 2.0 * p
    if kind == "square":
        return 1.0 if p < 0.5 else -1.0
    return math.sin(2.0 * math.pi * p)


def _cp3_soft_clip(x: float, drive: float) -> float:
    """Asymmetric CP3-like saturator for dry-run synthetic takes."""
    u = x * drive
    # Mild even-harmonic asymmetry + odd tanh compression
    return math.tanh(u + 0.08 * u * u) / max(0.35, drive * 0.62)


def render_synthetic_take(
    take: TakeSpec,
    sample_rate: int = SAMPLE_RATE_DEFAULT,
    truth: dict[str, Any] | None = None,
) -> tuple[list[float], list[float]]:
    """Synthesize a realistic Matriarch-like stereo take for `--dry-run` or `--self-test`."""
    t_cfg = {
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
    if truth:
        t_cfg.update(truth)

    n_samples = int(round(take.duration_s * sample_rate))
    left = [0.0] * n_samples
    right = [0.0] * n_samples

    def active_note(t_s: float) -> tuple[int | None, float, float]:
        for n in take.notes:
            if n.start_s <= t_s < n.start_s + n.duration_s:
                return n.note, t_s - n.start_s, n.duration_s
        return None, 0.0, 0.0

    # Deterministic LCG for noise
    rng = 0x4D415452

    def next_noise() -> float:
        nonlocal rng
        rng = (1664525 * rng + 1013904223) & 0xFFFFFFFF
        return (rng / 2147483648.0) - 1.0

    stage = take.stage

    if stage == "osc_waveforms":
        if take.id == "osc_white_noise":
            gain = t_cfg["noise_output_scale"] * 0.5 * t_cfg["cp3_headroom"]
            for i in range(n_samples):
                note, _, _ = active_note(i / sample_rate)
                if note is not None:
                    v = next_noise() * gain
                    left[i] = v
                    right[i] = v
            return left, right

        if take.id == "osc_unison_drift":
            drifts = t_cfg["osc_drift_cents"]
            phases = [0.0, 0.0, 0.0, 0.0]
            gain = t_cfg["osc_output_scale"] * 0.25 * t_cfg["cp3_headroom"]
            for i in range(n_samples):
                note, _, _ = active_note(i / sample_rate)
                if note is not None:
                    s = 0.0
                    for o in range(4):
                        hz = _midi_to_hz(note) * (2.0 ** (drifts[o] / 1200.0))
                        phases[o] += hz / sample_rate
                        s += _render_waveform("saw", phases[o])
                    v = s * gain
                    left[i] = v
                    right[i] = v
            return left, right

        wf = take.expected_params.get("waveform", "saw")
        phase = 0.0
        gain = t_cfg["osc_output_scale"] * 0.5 * t_cfg["cp3_headroom"]
        for i in range(n_samples):
            note, _, _ = active_note(i / sample_rate)
            if note is not None:
                phase += _midi_to_hz(note) / sample_rate
                v = _render_waveform(wf, phase) * gain
                left[i] = v
                right[i] = v
        return left, right

    if stage == "cp3_mixer":
        level = float(take.expected_params.get("level_norm", 0.5))
        drive = t_cfg["cp3_base_drive"] + level * t_cfg["cp3_drive_scale"]
        headroom = t_cfg["cp3_headroom"]
        scale = t_cfg["osc_output_scale"]
        phase = 0.0
        for i in range(n_samples):
            note, _, _ = active_note(i / sample_rate)
            if note is not None:
                phase += _midi_to_hz(note) / sample_rate
                # Use pure sine/triangle fundamental so harmonics directly measure CP3 nonlinearity
                raw = math.sin(2.0 * math.pi * phase) * level * scale
                v = _cp3_soft_clip(raw, drive) * headroom
                left[i] = v
                right[i] = v
        return left, right

    if stage == "ladder_filter":
        if take.id == "filter_self_osc_sine":
            phase = 0.0
            amp = 0.45 * min(1.2, t_cfg["ladder_max_res"])
            for i in range(n_samples):
                note, _, _ = active_note(i / sample_rate)
                if note is not None:
                    # 1:1 tracking centered at C4 = 1046.5 Hz (2 octaves above key)
                    hz = _midi_to_hz(note) * 4.0
                    hz = max(t_cfg["cutoff_min_hz"], min(t_cfg["cutoff_max_hz"], hz))
                    phase += hz / sample_rate
                    v = math.sin(2.0 * math.pi * phase) * amp
                    left[i] = v
                    right[i] = v
            return left, right

        if take.id == "filter_cutoff_sweep":
            phase = 0.0
            lp = 0.0
            fmin = t_cfg["cutoff_min_hz"]
            fmax = t_cfg["cutoff_max_hz"]
            for i in range(n_samples):
                note, rel_s, dur_s = active_note(i / sample_rate)
                if note is not None:
                    frac = max(0.0, min(1.0, rel_s / max(1e-6, dur_s)))
                    fc = fmin * ((fmax / fmin) ** frac)
                    k = 1.0 - math.exp(-2.0 * math.pi * fc / sample_rate)
                    phase += _midi_to_hz(note) / sample_rate
                    x = _render_waveform("saw", phase) * 0.45
                    lp += k * (x - lp)
                    left[i] = lp
                    right[i] = lp
            return left, right

        # Resonance step takes: passband bass drop depends on ladder_comp & res^ladder_res_curve
        res_norm = float(take.expected_params.get("res_norm", 0.5))
        r_int = (res_norm ** t_cfg["ladder_res_curve"]) * t_cfg["ladder_max_res"]
        bass_gain = 1.0 / (1.0 + 3.2 * (1.0 - t_cfg["ladder_comp"]) * r_int)
        peak_amp = 0.30 * (r_int ** 2.2)
        phase = 0.0
        res_phase = 0.0
        fc = 1_000.0
        k = 1.0 - math.exp(-2.0 * math.pi * fc / sample_rate)
        lp = 0.0
        for i in range(n_samples):
            note, _, _ = active_note(i / sample_rate)
            if note is not None:
                phase += _midi_to_hz(note) / sample_rate
                res_phase += fc / sample_rate
                x = _render_waveform("saw", phase) * 0.42
                lp += k * (x - lp)
                v = math.tanh((lp * bass_gain + math.sin(2.0 * math.pi * res_phase) * peak_amp) * t_cfg["ladder_drive"]) / t_cfg["ladder_drive"]
                left[i] = v
                right[i] = v
        return left, right

    if stage == "dual_filter":
        routing = take.expected_params.get("routing", "stereo_lp_lp")
        phase = 0.0
        lp1 = 0.0
        lp2 = 0.0
        k1 = 1.0 - math.exp(-2.0 * math.pi * 500.0 / sample_rate)
        k2 = 1.0 - math.exp(-2.0 * math.pi * 2000.0 / sample_rate)
        for i in range(n_samples):
            note, _, _ = active_note(i / sample_rate)
            if note is not None:
                phase += _midi_to_hz(note) / sample_rate
                x = _render_waveform("saw", phase) * 0.42
                lp1 += k1 * (x - lp1)
                lp2 += k2 * (x - lp2)
                if routing == "stereo_lp_lp":
                    left[i], right[i] = lp1, lp2
                elif routing == "series_hp_lp":
                    hp = x - lp1
                    lp2 += k2 * (hp - lp2)
                    left[i], right[i] = lp2, lp2
                else:
                    left[i] = 0.65 * lp1 + 0.35 * lp2
                    right[i] = 0.35 * lp1 + 0.65 * lp2
        return left, right

    if stage == "envelopes":
        seg = take.expected_params.get("segment", "attack")
        nominal_s = float(take.expected_params.get("nominal_s", 0.3))
        scale_key = f"env_{seg}_scale"
        tau = max(t_cfg["env_min_s"], min(t_cfg["env_max_s"], nominal_s * t_cfg[scale_key]))
        n0 = take.notes[0]
        on_s = n0.start_s
        off_s = n0.start_s + n0.duration_s
        phase = 0.0
        hz = _midi_to_hz(n0.note)
        for i in range(n_samples):
            t_s = i / sample_rate
            phase += hz / sample_rate
            osc = _render_waveform("saw", phase) * 0.5
            env = 0.0
            if seg == "attack":
                if on_s <= t_s < off_s:
                    env = 1.0 - math.exp(-(t_s - on_s) / max(1e-4, tau * 0.45))
            elif seg == "decay":
                if on_s <= t_s < off_s:
                    env = math.exp(-(t_s - on_s) / max(1e-4, tau * 0.45))
            else:  # release
                if on_s <= t_s < off_s:
                    env = 1.0
                elif t_s >= off_s:
                    env = math.exp(-(t_s - off_s) / max(1e-4, tau * 0.45))
            v = osc * env
            left[i] = v
            right[i] = v
        return left, right

    if stage == "bbd_delay":
        bbd_test = take.expected_params.get("bbd_test", "time_med")
        ping_pong = bool(take.expected_params.get("ping_pong", False))
        if bbd_test == "time_short":
            delay_ms = t_cfg["bbd_min_ms"]
            fb = 0.62
        elif bbd_test == "time_long":
            delay_ms = t_cfg["bbd_max_ms"]
            fb = 0.62
        elif bbd_test == "feedback_sat":
            delay_ms = 180.0
            fb = 0.88
        else:
            delay_ms = 200.0
            fb = 0.65

        buf_len = 65_536
        buf_l = [0.0] * buf_len
        buf_r = [0.0] * buf_len
        w_idx = 0
        lp_l = 0.0
        lp_r = 0.0
        k_lp = 1.0 - math.exp(-2.0 * math.pi * t_cfg["bbd_lpf_hz"] / sample_rate)
        sat = max(0.1, t_cfg["bbd_feedback_sat"])
        inv_sat = 1.0 / sat
        delay_samps = delay_ms * 0.001 * sample_rate
        mod_samps = t_cfg["bbd_mod_depth_ms"] * 0.001 * sample_rate
        mod_rate = t_cfg["bbd_mod_rate_hz"]

        n0 = take.notes[0]
        wf = "saw" if bbd_test == "hf_rolloff" else "triangle"
        phase = 0.0
        hz = _midi_to_hz(n0.note)

        for i in range(n_samples):
            t_s = i / sample_rate
            inp = 0.0
            if n0.start_s <= t_s < n0.start_s + 0.04:
                phase += hz / sample_rate
                env = math.exp(-(t_s - n0.start_s) / 0.012)
                inp = _render_waveform(wf, phase) * env * 0.75

            dl = delay_samps + mod_samps * math.sin(2.0 * math.pi * mod_rate * t_s)
            dr = delay_samps + mod_samps * math.cos(2.0 * math.pi * mod_rate * 1.07 * t_s)

            def _read(buf: list[float], d: float) -> float:
                di = int(d)
                fr = d - di
                i0 = (w_idx - di) % buf_len
                i1 = (i0 - 1) % buf_len
                return buf[i0] + fr * (buf[i1] - buf[i0])

            wet_l = _read(buf_l, dl)
            wet_r = _read(buf_r, dr)
            lp_l += k_lp * (wet_l - lp_l)
            lp_r += k_lp * (wet_r - lp_r)

            if ping_pong:
                wl = math.tanh((inp + lp_r * fb) * sat) * inv_sat
                wr = math.tanh((lp_l * fb) * sat) * inv_sat
            else:
                wl = math.tanh((inp + lp_l * fb) * sat) * inv_sat
                wr = math.tanh((inp + lp_r * fb) * sat) * inv_sat

            buf_l[w_idx] = wl
            buf_r[w_idx] = wr
            w_idx = (w_idx + 1) % buf_len

            left[i] = 0.5 * inp + 0.5 * wet_l
            right[i] = 0.5 * inp + 0.5 * wet_r
        return left, right

    return left, right


# ---------------------------------------------------------------------------
# Live Hardware Capture (optional sounddevice + mido)
# ---------------------------------------------------------------------------


def _import_live_deps() -> tuple[Any, Any]:
    missing = []
    try:
        import sounddevice as sd  # type: ignore[import-not-found]
    except ImportError:
        sd = None
        missing.append("sounddevice")
    try:
        import mido  # type: ignore[import-not-found]
    except ImportError:
        mido = None
        missing.append("mido python-rtmidi")
    if missing:
        sys.stderr.write(
            "Error: live hardware capture requires optional packages: "
            + ", ".join(missing)
            + "\nInstall them on your capture laptop with:\n"
            "  python3 -m pip install sounddevice mido python-rtmidi\n"
            "Or run with --dry-run / --export-midi (zero dependencies).\n"
        )
        sys.exit(2)
    return sd, mido


def list_hardware_devices() -> None:
    sd, mido = _import_live_deps()
    print("=== MIDI Output Ports ===")
    for idx, name in enumerate(mido.get_output_names()):
        print(f"  [{idx}] {name}")
    print("\n=== Audio Input Devices ===")
    for idx, dev in enumerate(sd.query_devices()):
        if dev["max_input_channels"] >= 2:
            print(f"  [{idx}] {dev['name']} (in={dev['max_input_channels']}, sr={int(dev['default_samplerate'])})")


def record_live_take(
    take: TakeSpec,
    sd: Any,
    mido: Any,
    midi_out: Any,
    channel: int,
    audio_device: str | int | None,
    sample_rate: int,
) -> tuple[list[float], list[float]]:
    """Play MIDI stimulus to the Matriarch while recording stereo audio."""
    ch = max(0, min(15, channel - 1))
    n_frames = int(round(take.duration_s * sample_rate))
    recording = sd.rec(
        n_frames,
        samplerate=sample_rate,
        channels=CHANNELS,
        dtype="float32",
        device=audio_device,
    )

    # Schedule note-on and note-off events in chronological order
    schedule: list[tuple[float, str, int, int]] = []
    for n in take.notes:
        schedule.append((n.start_s, "note_on", n.note, n.velocity))
        schedule.append((n.start_s + n.duration_s, "note_off", n.note, 0))
    schedule.sort(key=lambda e: e[0])

    t0 = time.perf_counter()
    try:
        for ev_time, msg_type, note, vel in schedule:
            wait = ev_time - (time.perf_counter() - t0)
            if wait > 0:
                time.sleep(wait)
            midi_out.send(mido.Message(msg_type, channel=ch, note=note, velocity=vel))
        sd.wait()
    finally:
        # All Notes Off safety
        midi_out.send(mido.Message("control_change", channel=ch, control=123, value=0))

    left = [float(recording[i, 0]) for i in range(n_frames)]
    right = [float(recording[i, 1]) for i in range(n_frames)]
    return left, right


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Portable Moog Matriarch hardware capture & Logic Pro MIDI stimulus tool."
    )
    p.add_argument(
        "--out",
        type=Path,
        default=None,
        help="Output session directory (default: ./matriarch-capture-YYYYMMDD-HHMMSS).",
    )
    p.add_argument(
        "--stage",
        choices=("all",) + STAGES,
        default="all",
        help="Capture only one calibration stage, or 'all' (default).",
    )
    p.add_argument(
        "--sample-rate",
        type=int,
        default=SAMPLE_RATE_DEFAULT,
        help=f"Audio sample rate in Hz (default: {SAMPLE_RATE_DEFAULT}).",
    )
    p.add_argument(
        "--midi-out",
        type=str,
        default=None,
        help="MIDI output port name substring (e.g. 'Matriarch').",
    )
    p.add_argument(
        "--midi-channel",
        type=int,
        default=1,
        help="MIDI channel 1-16 (default: 1).",
    )
    p.add_argument(
        "--audio-in",
        type=str,
        default=None,
        help="Audio input device index or name substring.",
    )
    p.add_argument(
        "--list-devices",
        action="store_true",
        help="List available MIDI outputs and stereo audio inputs, then exit.",
    )
    p.add_argument(
        "--dry-run",
        action="store_true",
        help="Generate synthetic 48 kHz 24-bit WAV takes + session.json without opening any devices.",
    )
    p.add_argument(
        "--export-midi",
        type=Path,
        nargs="?",
        const=Path("matriarch_calibration_stimulus.mid"),
        default=None,
        help="Export a Standard MIDI File (.mid) with markers for Logic Pro / DAW bounce.",
    )
    p.add_argument(
        "--bpm",
        type=int,
        default=120,
        help="Tempo for --export-midi (default: 120 BPM).",
    )
    p.add_argument(
        "--non-interactive",
        action="store_true",
        help="Skip interactive Enter prompts between takes (for --dry-run / automation).",
    )
    p.add_argument(
        "--notes",
        type=str,
        default="",
        help="Optional session notes saved in session.json (e.g., audio interface, preamp gain).",
    )
    return p.parse_args(argv)


def _select_midi_port(mido: Any, query: str | None) -> str:
    ports = list(mido.get_output_names())
    if not ports:
        sys.stderr.write("Error: no MIDI output ports found.\n")
        sys.exit(2)
    if query:
        for name in ports:
            if query.lower() in name.lower():
                return name
        sys.stderr.write(f"Error: no MIDI output matching {query!r}. Available: {ports}\n")
        sys.exit(2)
    for name in ports:
        if "matriarch" in name.lower() or "moog" in name.lower():
            return name
    return ports[0]


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)

    if args.list_devices:
        list_hardware_devices()
        return 0

    all_takes = build_take_plan()
    takes = all_takes if args.stage == "all" else [t for t in all_takes if t.stage == args.stage]

    timestamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%d-%H%M%S")
    out_dir: Path = args.out or Path(f"matriarch-capture-{timestamp}")

    # Mode 1: --export-midi (Logic Pro / DAW workflow)
    if args.export_midi is not None:
        midi_path = args.export_midi
        if not midi_path.is_absolute() and args.out is not None:
            midi_path = out_dir / midi_path
        cues = export_stimulus_midi(takes, midi_path, channel=args.midi_channel, bpm=args.bpm)

        session_dir = args.out or midi_path.parent
        session_dir.mkdir(parents=True, exist_ok=True)
        (session_dir / "takes").mkdir(parents=True, exist_ok=True)
        session = {
            "schema_version": SCHEMA_VERSION,
            "created_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
            "mode": "daw_export",
            "sample_rate": args.sample_rate,
            "bit_depth": BIT_DEPTH,
            "channels": CHANNELS,
            "midi_file": str(midi_path.name),
            "bpm": args.bpm,
            "hardware": {
                "synth": "Moog Matriarch",
                "midi_channel": args.midi_channel,
                "notes": args.notes or "Exported MIDI stimulus for DAW / Logic Pro bounce.",
            },
            "takes": [
                {
                    "id": t.id,
                    "stage": t.stage,
                    "title": t.title,
                    "panel_setup": t.panel_setup,
                    "duration_s": t.duration_s,
                    "wav_file": f"takes/{t.id}.wav",
                    "midi_events": [dataclasses.asdict(n) for n in t.notes],
                    "expected_params": t.expected_params,
                    "daw_cue": cue,
                    "captured": False,
                }
                for t, cue in zip(takes, cues)
            ],
        }
        session_path = session_dir / "session.json"
        session_path.write_text(json.dumps(session, indent=2) + "\n", encoding="utf-8")
        print(f"Exported MIDI stimulus: {midi_path} ({len(takes)} takes, {args.bpm} BPM)")
        print(f"Wrote session template: {session_path}")
        print(
            "\nNext steps in Logic Pro (or any DAW):\n"
            f"  1. Set project sample rate to {args.sample_rate} Hz and tempo to {args.bpm} BPM.\n"
            f"  2. Import {midi_path.name} onto an External MIDI track routed to Moog Matriarch (Ch {args.midi_channel}).\n"
            "  3. Arm a stereo audio track fed by Matriarch Main Out L/R (24-bit).\n"
            "  4. Follow the MIDI Markers to set knobs between takes, then bounce each take to:\n"
            f"     {session_dir / 'takes'}/<take_id>.wav\n"
            f"  5. Run: python3 tools/capture/fit_calibration.py {session_dir}"
        )
        return 0

    # Mode 2 (--dry-run) or Mode 3 (Live capture)
    out_dir.mkdir(parents=True, exist_ok=True)
    takes_dir = out_dir / "takes"
    takes_dir.mkdir(parents=True, exist_ok=True)

    sd = mido = midi_out = None
    midi_port_name = "dry-run"
    audio_device_label = "dry-run"
    audio_device_arg: str | int | None = None

    if not args.dry_run:
        sd, mido = _import_live_deps()
        midi_port_name = _select_midi_port(mido, args.midi_out)
        if args.audio_in is not None:
            audio_device_arg = int(args.audio_in) if args.audio_in.isdigit() else args.audio_in
            audio_device_label = str(args.audio_in)
        else:
            audio_device_label = "default"
        midi_out = mido.open_output(midi_port_name)

    print(
        f"Moog Matriarch Capture ({'DRY-RUN' if args.dry_run else 'LIVE'})\n"
        f"  Output dir : {out_dir}\n"
        f"  Format     : {args.sample_rate} Hz / {BIT_DEPTH}-bit / stereo WAV\n"
        f"  MIDI out   : {midi_port_name} (ch {args.midi_channel})\n"
        f"  Audio in   : {audio_device_label}\n"
        f"  Takes      : {len(takes)}\n"
    )

    recorded_takes: list[dict[str, Any]] = []
    current_stage = ""

    try:
        for idx, take in enumerate(takes, start=1):
            if take.stage != current_stage:
                current_stage = take.stage
                print(f"\n=== Stage: {current_stage} ===")

            print(f"[{idx:02d}/{len(takes):02d}] {take.id} — {take.title}")
            print(f"        Setup: {take.panel_setup}")

            if not args.dry_run and not args.non_interactive:
                resp = input("        Press [Enter] to record, 's' to skip, or 'q' to finish: ").strip().lower()
                if resp == "q":
                    break
                if resp == "s":
                    recorded_takes.append(
                        {
                            "id": take.id,
                            "stage": take.stage,
                            "title": take.title,
                            "panel_setup": take.panel_setup,
                            "duration_s": take.duration_s,
                            "wav_file": f"takes/{take.id}.wav",
                            "midi_events": [dataclasses.asdict(n) for n in take.notes],
                            "expected_params": take.expected_params,
                            "captured": False,
                        }
                    )
                    continue

            if args.dry_run:
                left, right = render_synthetic_take(take, sample_rate=args.sample_rate)
            else:
                left, right = record_live_take(
                    take,
                    sd=sd,
                    mido=mido,
                    midi_out=midi_out,
                    channel=args.midi_channel,
                    audio_device=audio_device_arg,
                    sample_rate=args.sample_rate,
                )

            wav_rel = f"takes/{take.id}.wav"
            peak_dbfs, rms_dbfs = write_wav_24bit_stereo(
                out_dir / wav_rel, left, right, sample_rate=args.sample_rate
            )
            clip_warn = " [CLIPPING!]" if peak_dbfs > -0.3 else ""
            print(f"        Saved {wav_rel} (peak={peak_dbfs:.1f} dBFS, rms={rms_dbfs:.1f} dBFS){clip_warn}")

            recorded_takes.append(
                {
                    "id": take.id,
                    "stage": take.stage,
                    "title": take.title,
                    "panel_setup": take.panel_setup,
                    "duration_s": take.duration_s,
                    "wav_file": wav_rel,
                    "midi_events": [dataclasses.asdict(n) for n in take.notes],
                    "expected_params": take.expected_params,
                    "captured": True,
                    "peak_dbfs": peak_dbfs,
                    "rms_dbfs": rms_dbfs,
                }
            )
    finally:
        if midi_out is not None:
            midi_out.close()

    session = {
        "schema_version": SCHEMA_VERSION,
        "created_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "mode": "dry_run" if args.dry_run else "live",
        "sample_rate": args.sample_rate,
        "bit_depth": BIT_DEPTH,
        "channels": CHANNELS,
        "hardware": {
            "synth": "Moog Matriarch",
            "midi_port": midi_port_name,
            "midi_channel": args.midi_channel,
            "audio_device": audio_device_label,
            "notes": args.notes,
        },
        "takes": recorded_takes,
    }
    session_path = out_dir / "session.json"
    session_path.write_text(json.dumps(session, indent=2) + "\n", encoding="utf-8")
    print(f"\nSession complete! Metadata written to {session_path}")
    print(f"Next: python3 tools/capture/fit_calibration.py {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
