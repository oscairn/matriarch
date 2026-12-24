# Oscairn Matriarch — Overview

Oscairn Matriarch models the signal path and semi-modular workflow of the Moog Matriarch in portable `#![no_std]` Rust using `oscairn/va-dsp`.

## Signal Flow

```
  [Osc 1..4 (Paraphony 1/2/4, Hard Sync, Glide)] + [White Noise]
                               │
                               ▼
                 [CP3-Style Asymmetric Mixer]
                               │
                               ▼
        [Dual 24 dB Ladder Filters (Filter 1 & Filter 2)]
          • Stereo LP/LP   (F1 → L, F2 → R)
          • Series HP/LP   (F1 HP24 → F2 LP24 → L/R)
          • Parallel LP/LP (F1 LP24 + F2 LP24 → L/R)
                               │
                               ▼
               [Stereo VCA (Amp EG / VcaCvIn)]
                               │
                               ▼
        [Stereo Analog BBD Delay (Stereo / Ping-Pong)]
                               │
                               ▼
                       [Master Volume]
```

## Semi-Modular Patchbay & Normalling

Each destination jack has a default (normalled) modulation connection:

| Destination | Normalled Connection |
|---|---|
| `Cutoff1In` | Filter EG × Env Amount + LFO × Cutoff Mod |
| `Cutoff2In` | Filter EG × Env Amount + LFO × Cutoff Mod |
| `PitchAllIn` | LFO × (Pitch Mod + Mod Wheel) |
| `Osc2PitchIn` | `0.0` (unmodulated) |
| `PwIn` | LFO × PW Mod |
| `VcaCvIn` | Amp EG (scaled by velocity) |
| `DelayTimeIn` | `0.0` |
| `DelayFeedbackIn` | `0.0` |

When one or more patch cords target a destination, the normalled signal for that destination is broken and replaced by the attenuverted sum of the patched sources (`LfoOut`, `FilterEnvOut`, `AmpEnvOut`, `KbCv`, `KbVel`, `ModWheel`, `Osc1Out`–`Osc4Out`, `NoiseOut`).

## Hardware Calibration

`matriarch_core::Calibration` centralizes every analog transfer constant (CP3 mixer saturation & asymmetry, ladder drive/compensation/resonance response, envelope time/curve scaling, BBD low-pass damping & clock modulation, and per-oscillator analog drift). Defaults provide musical Moog Matriarch-inspired voicing now and allow direct replacement with bench-measured hardware curves later without changing the DSP topology.
