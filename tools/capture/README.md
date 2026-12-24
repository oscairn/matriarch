# Moog Matriarch Hardware Capture & Calibration Tools

Portable Python 3 tools for capturing analog hardware measurements from a physical **Moog Matriarch** over USB MIDI + stereo audio on any macOS, Linux, or Windows laptop, and fitting the exact constants for [`crates/matriarch-core/src/calibration.rs`](../../crates/matriarch-core/src/calibration.rs).

## Quick Start

### Option A: Direct Laptop Capture (Python + USB MIDI + Audio Interface)

1. Connect the Matriarch to your laptop via **USB** (MIDI) and route **Main Out L/R** into a stereo line input on your audio interface.
2. **Gain staging:** Set Osc 1 Sawtooth to 12 o'clock, Filter fully open, Master Volume so your interface peaks around **-12 dBFS** (leaves headroom for 5 o'clock CP3 overdrive and full filter self-oscillation without clipping the ADC).
3. Install the optional live-capture packages on the laptop:
   ```bash
   python3 -m pip install sounddevice mido python-rtmidi
   ```
4. List your MIDI and audio devices, then run the guided capture:
   ```bash
   python3 tools/capture/capture_matriarch.py --list-devices
   python3 tools/capture/capture_matriarch.py --midi-out "Matriarch" --out ./matriarch-hw-session
   ```
   The script prompts you through each knob setting, plays the MIDI stimulus, and writes **48 kHz 24-bit stereo WAV** takes under `takes/` plus `session.json`.

### Option B: Logic Pro / DAW Workflow (Zero Python Dependencies)

If you prefer recording in Logic Pro (or any DAW):

1. Export the Standard MIDI File (`.mid`) with Markers and a `session.json` template:
   ```bash
   python3 tools/capture/capture_matriarch.py --export-midi --out ./matriarch-daw-session
   ```
2. In Logic Pro:
   - Set the project to **48 kHz** and **120 BPM** (4/4).
   - Drag `matriarch_calibration_stimulus.mid` onto an External MIDI track routed to the Matriarch (Channel 1).
   - Arm a stereo 24-bit audio track fed by Matriarch Main Out L/R.
   - Follow the MIDI Markers to turn knobs during the 4-bar gaps between takes, then bounce each take to `./matriarch-daw-session/takes/<take_id>.wav`.

### Fit Calibration Constants for Rust

Once you have a captured session folder (from either Option A or Option B), run the pure-Python fitter (zero external dependencies):

```bash
python3 tools/capture/fit_calibration.py ./matriarch-hw-session
```

Copy the printed `Calibration` constructor into [`crates/matriarch-core/src/calibration.rs`](../../crates/matriarch-core/src/calibration.rs) (or write it directly to a file with `--out-rust`).

## Offline Verification (No Hardware Needed)

Both scripts work offline with the Python 3 standard library only:

```bash
# Preview the full 6-stage capture flow and generate synthetic 48 kHz 24-bit WAV takes
python3 tools/capture/capture_matriarch.py --dry-run --non-interactive --out /tmp/matriarch-dry-run

# Fit the dry-run session
python3 tools/capture/fit_calibration.py /tmp/matriarch-dry-run

# Run the built-in self-test against custom ground-truth analog parameters
python3 tools/capture/fit_calibration.py --self-test
```

## The 6 Capture Stages

| # | Stage (`--stage`) | What is measured | Fitted `Calibration` fields |
|---|---|---|---|
| 1 | `osc_waveforms` | Triangle, Saw, Ramp, Square (C2-C5), 4-osc unison drift, white noise | `osc_drift_cents`, `osc_output_scale`, `noise_output_scale` |
| 2 | `cp3_mixer` | Osc 1 Triangle at 9, 12, 2, 3, 5 o'clock (THD, even/odd asymmetry, compression) | `cp3_base_drive`, `cp3_drive_scale`, `cp3_headroom` |
| 3 | `ladder_filter` | Resonance at 9, 12, 2, 3, 4 o'clock + slow cutoff sweep + pure self-osc sine (C2-C5) | `ladder_drive`, `ladder_comp`, `ladder_res_curve`, `ladder_max_res`, `cutoff_min_hz`, `cutoff_max_hz`, `cutoff_cv_octaves` |
| 4 | `dual_filter` | Stereo LP/LP, Series HP/LP, Parallel LP/LP with Spacing offset | Verifies L/R separation, series dual-mono summing, and parallel blend |
| 5 | `envelopes` | Fast / Medium / Slow Attack, Decay, and Release curves (10%-90% time constants) | `env_min_s`, `env_max_s`, `env_attack_scale`, `env_decay_scale`, `env_release_scale` |
| 6 | `bbd_delay` | Short / Med / Long delay time, feedback saturation, HF rolloff per repeat, Stereo Ping-Pong | `bbd_min_ms`, `bbd_max_ms`, `bbd_lpf_hz`, `bbd_feedback_sat`, `bbd_mod_depth_ms`, `bbd_mod_rate_hz` |

Use `--stage <name>` on `capture_matriarch.py` to re-record a single stage without redoing the entire session.
