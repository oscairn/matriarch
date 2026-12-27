// SPDX-License-Identifier: AGPL-3.0-or-later
//! `no_std` semi-modular 4-voice paraphonic analog synthesizer engine inspired by the Moog Matriarch,
//! built on [`va_dsp`].
//!
//! Only making an [`Engine`] and changing its sample rate or calibration allocate (the delay lines); no OS calls, suitable for embedded targets (`aarch64-unknown-none`)
//! and real-time audio threads.
#![no_std]

extern crate alloc;

pub mod arp;
pub mod calibration;
pub mod cp3;
pub mod delay;
pub mod drift;
pub mod engine;
pub mod jacks;
pub mod ladder;
pub mod params;
pub mod patchbay;
pub mod seq;

pub use calibration::Calibration;
pub use cp3::{Cp3Mixer, Cp3Params};
pub use delay::BbdDelay;
pub use drift::AnalogDrift;
pub use engine::{Engine, Note, MAX_VOICES};
pub use jacks::{JackIn, JackOut};
pub use ladder::AnalogLadder;
pub use params::{
    ArpMode, ArpSource, FilterRouting, LfoShape, OscOctave, OscSettings, OscWaveform, Panel, ParaphonyMode, PitchAssign, Settings, TrigMode, VcaMode,
};
pub use patchbay::{PatchCord, PatchDest, PatchSignals, PatchSource, Patchbay, MAX_PATCH_CORDS};
pub use seq::{Sequence, Sequencer, Step};
