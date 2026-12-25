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

## Patch Slots

The four attenuverted slots on the Patchbay page. Each destination jack has a default (normalled) modulation connection:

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

## Panel Jacks

Every input jack is a parameter that names the output patched into it: `Normalled` (no cable), `Dead Patch` (0 V, which
only breaks the normal) or one of 42 outputs. One output can feed any number of inputs. Signals are in volts (audio and
LFOs ±5 V, envelopes 0 to 8 V, pitch and rates 1 V per octave) and stop at ±12 V. A cable in a jack adds to its knob; the
patch slots above keep their own levels and work beside the jacks.

| Input | With no cable |
|---|---|
| Clock In | The arpeggiator's own clock (Rate, or the host's tempo) |
| HPF In | Noise |
| Atten 1, 2, 3 In | 8 V, so the knob is a voltage |
| Osc 2, 3, 4 Pitch | The pitch input before it |
| Mix Osc 1 to 4 In, Mix Noise In | The oscillators and the noise |
| VCF 1 In, VCF 2 In | The mixer (VCF 2: VCF 1 in the series mode) |
| Cutoff 2 In | Cutoff 1 In |
| VCA 1 In, VCA 2 In | The filters, as Filter Mode routes them |
| VCA 1 CV, VCA 2 CV | 8 V, full level |
| Filter and Amp Gate, Trig | The keyboard's gate; a cable in either jack of an envelope breaks it |
| Delay 1 In, Delay 2 In | VCA 1, VCA 2 |
| Delay Time 1, 2 | Delay Time |
| Delay FB 2 | Delay FB |
| Delay Sync In | The arpeggiator's clock |
| The others | 0 V |

Atten 1's output also adds to Atten 2's when it has no cable. A mult gives the mean of the outputs patched into it.

A cable that runs back up the signal path is one sample late, so any feedback patch is allowed.

## Later Controls

- **Arpeggiator**: Direction (Order, Fwd/Bwd with the end notes played twice, Random), 1 to 4 octaves, Hold, Step, Swing,
  Gate Length; off by default. With Clock on Host it takes the host's tempo, not its song position.
- **LFO Range** multiplies LFO Rate: 30 Hz as it reads, or up to 200 Hz or 1.3 kHz. **Shape Set** turns Triangle into a
  staircase stepped by the clock, Saw into a reverse saw and S&H into a smooth random.
- **Mod Wheel**: `Adds Vibrato`, or `Scales Mods` as on the hardware, where the wheel scales the three LFO amounts.
- **VCA Mode**: `Amp Env` opens both VCAs, `Split` gives VCA 1 the filter envelope, `Drone` leaves both open.
- **Parallel VCF 1**: `High Pass` makes the parallel mode the hardware's high-pass and low-pass pair.
- **Osc Square**: square or narrow pulse. **Sync Enable** turns every oscillator's sync off at once.
- **Delay Sync**: the delay follows the clock and Time picks the division.

At their defaults the engine runs the 0.1.x code path, and a state saves these controls only when they are off their
defaults.

## Where It Differs from the Hardware

- Defaults follow 0.1.x so that old states sound the same: the mod wheel adds vibrato, the parallel mode is two low-passes,
  Spacing moves VCF 2 (the hardware moves VCF 1) and the delay runs from 15 to 680 ms (35 to 780 ms).
- Extra jacks: HPF, the inverted envelopes, Spacing In, the VCA outputs, Ping-Pong In and separate Gate inputs.
- Estimates, not measurements: the narrow pulse's width, linear FM depth and coupling, and the depth of the pulse width and
  delay inputs.
- There is no step sequencer, Instrument In or tap tempo.

## Hardware Calibration

`matriarch_core::Calibration` centralizes every analog transfer constant (CP3 mixer saturation & asymmetry, ladder drive/compensation/resonance response, envelope time/curve scaling, BBD low-pass damping & clock modulation, and per-oscillator analog drift). Defaults provide musical Moog Matriarch-inspired voicing now and allow direct replacement with bench-measured hardware curves later without changing the DSP topology.
