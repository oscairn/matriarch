// SPDX-License-Identifier: AGPL-3.0-or-later
//! `no_std` semi-modular 4-voice paraphonic analog synthesizer engine inspired by the Moog Matriarch,
//! built on [`va_dsp`].
//!
//! Zero heap allocations, zero OS calls, suitable for embedded targets (`aarch64-unknown-none`)
//! and real-time audio threads.
#![no_std]

pub mod calibration;
pub mod delay;
pub mod engine;
pub mod params;
pub mod patchbay;

pub use calibration::Calibration;
pub use delay::BbdDelay;
pub use engine::{Engine, Note, MAX_VOICES};
pub use params::{FilterRouting, LfoShape, OscOctave, OscSettings, OscWaveform, ParaphonyMode, Settings, TrigMode};
pub use patchbay::{PatchCord, PatchDest, PatchSignals, PatchSource, Patchbay, MAX_PATCH_CORDS};
