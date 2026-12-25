# Oscairn Matriarch

Semi-modular 4-voice paraphonic analog synthesizer plugin (`org.oscairn.matriarch`), recreating the architecture of the Moog Matriarch on top of [`oscairn/va-dsp`](https://github.com/oscairn/va-dsp).

## Architecture

- **`crates/matriarch-core`** (`oscairn-matriarch-core`, `#![no_std]`, no heap allocation while it plays):
  - **4 Band-Limited Analog VCOs** (`va_dsp::osc::Oscillator` × 4) with **1 / 2 / 4-voice Paraphony**, Triangle / Saw / Reverse Saw / Square waveforms, `16'`/`8'`/`4'`/`2'` octave switches, Osc 2–4 fine tuning, hard sync (`2→1`, `3→2`, `4→3`), smooth exponential glide, and White Noise (`va_dsp::osc::NoiseGen`).
  - **CP3-Style Mixer** with warm asymmetric transistor overdrive when pushed past noon.
  - **Dual 24 dB/oct Transistor Ladder Filters** (`va_dsp::filter::LadderFilter` × 2) with 3 routing modes (`Stereo LP/LP`, `Series HP/LP`, `Parallel LP/LP`), Master Cutoff, Filter 2 Spacing, independent Resonance 1 & 2 (up to self-oscillation), bipolar Envelope Amount, and Keyboard Tracking.
  - **Dual Exponential ADSR Envelopes** (Filter EG & Amp EG) with Single-Trig (legato) and Multi-Trig paraphonic gating, plus a **Modulation LFO** (`Triangle`, `Saw`, `Square`, `Sine`, `Sample & Hold`).
  - **Stereo Analog BBD Delay** with Time, Spacing, Feedback, Mix, Stereo / Ping-Pong routing, bucket-brigade LP damping, feedback soft saturation, and subtle analog clock modulation.
  - **Normalled Semi-Modular Patchbay** (`Patchbay`, fixed 16-cord capacity, zero allocations) where patching a cord into a destination cleanly overrides its normalled internal route.
  - **Panel jacks** (`jacks`): the 61 input jacks each take any of 42 outputs or a dead patch, with the hardware's normals, plus the Utilities (high-pass filter, three attenuators, two mults, second LFO), VCA modes and an **arpeggiator** and a **256-step sequencer** with clock, swing, hold and tap tempo (`arp`, `seq`). [docs/overview.md](docs/overview.md) lists them all.
  - **Hardware Calibration (`Calibration`)**: structured analog curve parameters ready to drop in measurements from a physical Moog Matriarch.
- **`crates/matriarch-clap`** (`oscairn-matriarch`): CLAP instrument plugin built on `oscairn-plugin`, with `oscairn.voice-budget`, pitch bend, mod wheel, aftertouch, sustain and expression pedals, deterministic state save/load, `Layouts/matriarch.json` (a page for each section of the panel, its jacks inline, envelopes to drag and lights that blink with the two LFOs through `oscairn.widget-data`), and `tools/release/init_library.py`.

## Build & Test

```sh
cargo test --workspace
cargo build --release -p oscairn-matriarch
cargo build --release -p oscairn-matriarch-core --target aarch64-unknown-none
```

## License

`AGPL-3.0-or-later`. See [LICENSE](LICENSE).
