// SPDX-License-Identifier: AGPL-3.0-or-later
//! Panel parameters and enum selectors for Oscairn Matriarch.

use crate::patchbay::{PatchCord, MAX_PATCH_CORDS};

/// Paraphonic voice allocation mode (matching Matriarch's 1 / 2 / 4 voice paraphony).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ParaphonyMode {
    /// All 4 oscillators track the active monophonic note.
    Mono = 0,
    /// Oscillators 1+2 track voice 0; Oscillators 3+4 track voice 1.
    Duo = 1,
    /// Oscillators 1..4 independently track up to 4 simultaneous notes.
    #[default]
    Quad = 2,
}

impl ParaphonyMode {
    pub const NAMES: [&'static str; 3] = ["Mono", "2-Voice", "4-Voice"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            0 => Self::Mono,
            1 => Self::Duo,
            _ => Self::Quad,
        }
    }

    #[inline]
    pub const fn voice_count(self) -> usize {
        match self {
            Self::Mono => 1,
            Self::Duo => 2,
            Self::Quad => 4,
        }
    }
}

/// Paraphonic envelope triggering mode.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TrigMode {
    /// Single-trigger (legato): envelopes trigger only when going from 0 to 1 held keys.
    #[default]
    Single = 0,
    /// Multi-trigger: envelopes retrigger on every new note-on.
    Multi = 1,
}

impl TrigMode {
    pub const NAMES: [&'static str; 2] = ["Single", "Multi"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        if v >= 0.5 {
            Self::Multi
        } else {
            Self::Single
        }
    }
}

/// Oscillator waveform selector (Matriarch's 4 analog VCO shapes).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OscWaveform {
    Triangle = 0,
    #[default]
    Saw = 1,
    /// Reverse sawtooth (ramp).
    RevSaw = 2,
    Square = 3,
}

impl OscWaveform {
    pub const NAMES: [&'static str; 4] = ["Triangle", "Saw", "Rev Saw", "Square"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            0 => Self::Triangle,
            1 => Self::Saw,
            2 => Self::RevSaw,
            _ => Self::Square,
        }
    }
}

/// Oscillator octave selector (`16'`, `8'`, `4'`, `2'`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OscOctave {
    Ft16 = 0,
    #[default]
    Ft8 = 1,
    Ft4 = 2,
    Ft2 = 3,
}

impl OscOctave {
    pub const NAMES: [&'static str; 4] = ["16'", "8'", "4'", "2'"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            0 => Self::Ft16,
            1 => Self::Ft8,
            2 => Self::Ft4,
            _ => Self::Ft2,
        }
    }

    /// Semitone offset relative to `8'` (concert pitch).
    #[inline]
    pub const fn semitones(self) -> f32 {
        match self {
            Self::Ft16 => -12.0,
            Self::Ft8 => 0.0,
            Self::Ft4 => 12.0,
            Self::Ft2 => 24.0,
        }
    }
}

/// Dual 24 dB ladder filter routing topology.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FilterRouting {
    /// Stereo LP/LP: Filter 1 (LP24) -> Left, Filter 2 (LP24) -> Right.
    #[default]
    StereoLpLp = 0,
    /// Series HP/LP: Filter 1 (HP24) -> Filter 2 (LP24) -> Stereo out.
    SeriesHpLp = 1,
    /// Parallel LP/LP: Filter 1 (LP24) + Filter 2 (LP24) in parallel.
    ParallelLpLp = 2,
}

impl FilterRouting {
    pub const NAMES: [&'static str; 3] = ["Stereo LP/LP", "Series HP/LP", "Parallel LP/LP"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            0 => Self::StereoLpLp,
            1 => Self::SeriesHpLp,
            _ => Self::ParallelLpLp,
        }
    }
}

/// Modulation LFO waveform selector.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LfoShape {
    #[default]
    Triangle = 0,
    Saw = 1,
    Square = 2,
    Sine = 3,
    SampleAndHold = 4,
}

impl LfoShape {
    pub const NAMES: [&'static str; 5] = ["Triangle", "Saw", "Square", "Sine", "S&H"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            0 => Self::Triangle,
            1 => Self::Saw,
            2 => Self::Square,
            3 => Self::Sine,
            _ => Self::SampleAndHold,
        }
    }

    #[inline]
    pub const fn to_va(self) -> va_dsp::lfo::LfoWave {
        match self {
            Self::Triangle => va_dsp::lfo::LfoWave::Triangle,
            Self::Saw => va_dsp::lfo::LfoWave::Saw,
            Self::Square => va_dsp::lfo::LfoWave::Square,
            Self::Sine => va_dsp::lfo::LfoWave::Sine,
            Self::SampleAndHold => va_dsp::lfo::LfoWave::SampleAndHold,
        }
    }
}

/// Per-oscillator panel settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OscSettings {
    pub waveform: OscWaveform,
    pub octave: OscOctave,
    /// Fine tuning in semitones (`-7.0..=+7.0`; ignored on Osc 1).
    pub tune_semitones: f32,
    /// Hard sync to the previous oscillator (`2->1`, `3->2`, `4->3`; ignored on Osc 1).
    pub hard_sync: bool,
    /// CP3 mixer input level (`0.0..=1.0`, `> 0.5` begins overdriving the CP3 mixer).
    pub level: f32,
}

impl Default for OscSettings {
    fn default() -> Self {
        Self { waveform: OscWaveform::Saw, octave: OscOctave::Ft8, tune_semitones: 0.0, hard_sync: false, level: 0.6 }
    }
}

/// Complete panel & patchbay state for Oscairn Matriarch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    // Play & global
    pub paraphony: ParaphonyMode,
    pub trig_mode: TrigMode,
    /// Portamento / glide time in seconds (`0.0..=2.0`).
    pub glide_s: f32,
    /// Master output volume in dB (`-48.0..=+12.0`).
    pub volume_db: f32,
    /// Pitch bend range in semitones (`0.0..=24.0`).
    pub pitch_bend_range: f32,
    /// Velocity sensitivity (`0.0..=1.0`).
    pub velocity_sens: f32,

    // 4 Oscillators + Noise + CP3 Mixer
    pub osc: [OscSettings; 4],
    pub noise_level: f32,
    /// Extra CP3 mixer overdrive (`0.0..=1.0`).
    pub cp3_drive: f32,

    // Dual 24 dB Ladder Filters
    pub filter_routing: FilterRouting,
    /// Master cutoff frequency in Hz (`20.0..=18000.0`).
    pub cutoff_hz: f32,
    /// Filter 2 cutoff spacing relative to Filter 1 in semitones (`-48.0..=+48.0`).
    pub filter_spacing_st: f32,
    /// Filter 1 resonance (`0.0..=1.0`).
    pub resonance_1: f32,
    /// Filter 2 resonance (`0.0..=1.0`).
    pub resonance_2: f32,
    /// Bipolar Filter EG amount (`-1.0..=+1.0`).
    pub filter_env_amount: f32,
    /// Keyboard tracking (`0.0..=1.0`, `1.0` = 1:1 pitch tracking).
    pub kb_track: f32,

    // Dual ADSR Envelopes (seconds, sustain 0..=1)
    pub filter_attack_s: f32,
    pub filter_decay_s: f32,
    pub filter_sustain: f32,
    pub filter_release_s: f32,

    pub amp_attack_s: f32,
    pub amp_decay_s: f32,
    pub amp_sustain: f32,
    pub amp_release_s: f32,

    // Modulation LFO
    pub lfo_rate_hz: f32,
    pub lfo_shape: LfoShape,
    /// Normalled LFO -> PitchAllIn depth (`0.0..=1.0`, up to ±2 semitones).
    pub lfo_pitch_mod: f32,
    /// Normalled LFO -> Cutoff1/2 depth (`0.0..=1.0`).
    pub lfo_cutoff_mod: f32,
    /// Normalled LFO -> PW depth (`0.0..=1.0`).
    pub lfo_pw_mod: f32,

    // Stereo Analog BBD Delay
    pub delay_time_ms: f32,
    /// Relative L/R delay time spacing (`-0.5..=+0.5`).
    pub delay_spacing: f32,
    pub delay_feedback: f32,
    pub delay_mix: f32,
    pub delay_ping_pong: bool,

    // Semi-Modular Patchbay cords
    pub patch_cords: [PatchCord; MAX_PATCH_CORDS],
}

impl Default for Settings {
    fn default() -> Self {
        let mut osc = [OscSettings::default(); 4];
        osc[0].level = 0.65;
        osc[1].level = 0.55;
        osc[1].tune_semitones = 0.08; // subtle analog warmth
        osc[2].level = 0.0;
        osc[3].level = 0.0;
        Self {
            paraphony: ParaphonyMode::Quad,
            trig_mode: TrigMode::Single,
            glide_s: 0.0,
            volume_db: -3.0,
            pitch_bend_range: 2.0,
            velocity_sens: 0.4,

            osc,
            noise_level: 0.0,
            cp3_drive: 0.25,

            filter_routing: FilterRouting::StereoLpLp,
            cutoff_hz: 1_800.0,
            filter_spacing_st: 0.0,
            resonance_1: 0.2,
            resonance_2: 0.2,
            filter_env_amount: 0.45,
            kb_track: 0.5,

            filter_attack_s: 0.01,
            filter_decay_s: 0.35,
            filter_sustain: 0.35,
            filter_release_s: 0.4,

            amp_attack_s: 0.005,
            amp_decay_s: 0.25,
            amp_sustain: 0.8,
            amp_release_s: 0.35,

            lfo_rate_hz: 3.5,
            lfo_shape: LfoShape::Triangle,
            lfo_pitch_mod: 0.0,
            lfo_cutoff_mod: 0.0,
            lfo_pw_mod: 0.0,

            delay_time_ms: 280.0,
            delay_spacing: 0.08,
            delay_feedback: 0.35,
            delay_mix: 0.2,
            delay_ping_pong: false,

            patch_cords: [PatchCord::EMPTY; MAX_PATCH_CORDS],
        }
    }
}
