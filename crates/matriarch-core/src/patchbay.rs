// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fixed-capacity, `#![no_std]`, zero-allocation normalled semi-modular patchbay.
//!
//! Each destination has a normalled internal connection. When one or more active [`PatchCord`]s
//! target a destination, the normalled route is broken and replaced by the attenuverted sum of
//! the patched sources.

/// Maximum number of simultaneous patch cords in the semi-modular patchbay.
pub const MAX_PATCH_CORDS: usize = 16;

/// Patchbay output jack (signal source).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PatchSource {
    #[default]
    None = 0,
    LfoOut = 1,
    FilterEnvOut = 2,
    AmpEnvOut = 3,
    KbCv = 4,
    KbVel = 5,
    ModWheel = 6,
    Osc1Out = 7,
    Osc2Out = 8,
    Osc3Out = 9,
    Osc4Out = 10,
    NoiseOut = 11,
}

impl PatchSource {
    pub const NAMES: [&'static str; 12] =
        ["Off", "LFO Out", "Filter EG", "Amp EG", "KB CV", "KB Vel", "Mod Wheel", "Osc 1 Out", "Osc 2 Out", "Osc 3 Out", "Osc 4 Out", "Noise Out"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            1 => Self::LfoOut,
            2 => Self::FilterEnvOut,
            3 => Self::AmpEnvOut,
            4 => Self::KbCv,
            5 => Self::KbVel,
            6 => Self::ModWheel,
            7 => Self::Osc1Out,
            8 => Self::Osc2Out,
            9 => Self::Osc3Out,
            10 => Self::Osc4Out,
            11 => Self::NoiseOut,
            _ => Self::None,
        }
    }
}

/// Patchbay input jack (modulation destination).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PatchDest {
    #[default]
    None = 0,
    Cutoff1In = 1,
    Cutoff2In = 2,
    PitchAllIn = 3,
    Osc2PitchIn = 4,
    PwIn = 5,
    VcaCvIn = 6,
    DelayTimeIn = 7,
    DelayFeedbackIn = 8,
}

impl PatchDest {
    pub const NAMES: [&'static str; 9] =
        ["Off", "Cutoff 1 In", "Cutoff 2 In", "Pitch All In", "Osc 2 Pitch In", "PW In", "VCA CV In", "Delay Time In", "Delay FB In"];

    #[inline]
    pub fn from_value(v: f32) -> Self {
        match (v + 0.5) as i32 {
            1 => Self::Cutoff1In,
            2 => Self::Cutoff2In,
            3 => Self::PitchAllIn,
            4 => Self::Osc2PitchIn,
            5 => Self::PwIn,
            6 => Self::VcaCvIn,
            7 => Self::DelayTimeIn,
            8 => Self::DelayFeedbackIn,
            _ => Self::None,
        }
    }
}

/// A single patch cord connecting a [`PatchSource`] to a [`PatchDest`] through an attenuverter (`-1..=+1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PatchCord {
    pub source: PatchSource,
    pub dest: PatchDest,
    /// Attenuverter depth in `[-1.0, +1.0]`.
    pub amount: f32,
}

impl PatchCord {
    pub const EMPTY: Self = Self { source: PatchSource::None, dest: PatchDest::None, amount: 0.0 };

    pub const fn new(source: PatchSource, dest: PatchDest, amount: f32) -> Self {
        Self { source, dest, amount }
    }

    #[inline]
    pub const fn is_active(self) -> bool {
        !matches!(self.source, PatchSource::None) && !matches!(self.dest, PatchDest::None)
    }
}

impl Default for PatchCord {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Snapshot of every patchbay output signal at the current sample.
#[derive(Clone, Copy, Debug, Default)]
pub struct PatchSignals {
    pub lfo: f32,
    pub filter_env: f32,
    pub amp_env: f32,
    /// Keyboard CV normalized around C4 (`(midi - 60) / 12`, i.e. 1 V/oct).
    pub kb_cv: f32,
    /// Note velocity in `[0, 1]`.
    pub kb_vel: f32,
    /// Mod wheel in `[0, 1]`.
    pub mod_wheel: f32,
    pub osc: [f32; 4],
    pub noise: f32,
}

impl PatchSignals {
    #[inline]
    pub const fn get(&self, source: PatchSource) -> f32 {
        match source {
            PatchSource::None => 0.0,
            PatchSource::LfoOut => self.lfo,
            PatchSource::FilterEnvOut => self.filter_env,
            PatchSource::AmpEnvOut => self.amp_env,
            PatchSource::KbCv => self.kb_cv,
            PatchSource::KbVel => self.kb_vel,
            PatchSource::ModWheel => self.mod_wheel,
            PatchSource::Osc1Out => self.osc[0],
            PatchSource::Osc2Out => self.osc[1],
            PatchSource::Osc3Out => self.osc[2],
            PatchSource::Osc4Out => self.osc[3],
            PatchSource::NoiseOut => self.noise,
        }
    }
}

/// Fixed-capacity normalled patchbay (`MAX_PATCH_CORDS` slots).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Patchbay {
    cords: [PatchCord; MAX_PATCH_CORDS],
    /// One bit per [`PatchDest`] with an active cord.
    patched: u16,
}

impl Default for Patchbay {
    fn default() -> Self {
        Self::new()
    }
}

impl Patchbay {
    pub const fn new() -> Self {
        Self { cords: [PatchCord::EMPTY; MAX_PATCH_CORDS], patched: 0 }
    }

    pub const fn from_cords(cords: [PatchCord; MAX_PATCH_CORDS]) -> Self {
        Self { patched: Self::destinations(&cords), cords }
    }

    const fn destinations(cords: &[PatchCord; MAX_PATCH_CORDS]) -> u16 {
        let (mut bits, mut i) = (0, 0);
        while i < MAX_PATCH_CORDS {
            if cords[i].is_active() {
                bits |= 1 << cords[i].dest as u16;
            }
            i += 1;
        }
        bits
    }

    pub fn cords(&self) -> &[PatchCord; MAX_PATCH_CORDS] {
        &self.cords
    }

    pub fn set_cords(&mut self, cords: [PatchCord; MAX_PATCH_CORDS]) {
        *self = Self::from_cords(cords);
    }

    pub fn set_cord(&mut self, slot: usize, cord: PatchCord) -> bool {
        if slot < MAX_PATCH_CORDS {
            self.cords[slot] = PatchCord { amount: cord.amount.clamp(-1.0, 1.0), ..cord };
            self.patched = Self::destinations(&self.cords);
            true
        } else {
            false
        }
    }

    pub fn clear_cord(&mut self, slot: usize) {
        if slot < MAX_PATCH_CORDS {
            self.cords[slot] = PatchCord::EMPTY;
            self.patched = Self::destinations(&self.cords);
        }
    }

    pub fn clear_all(&mut self) {
        *self = Self::new();
    }

    /// Returns `true` if any active cord is patched into `dest` (breaking its normalled connection).
    #[inline]
    pub fn is_patched(&self, dest: PatchDest) -> bool {
        self.patched & 1 << dest as u16 != 0
    }

    /// Evaluates destination `dest`: if patched, returns the attenuverted sum of all cords targeting
    /// `dest` (overriding `normal_value`); otherwise returns `normal_value`.
    #[inline]
    pub fn eval(&self, dest: PatchDest, signals: &PatchSignals, normal_value: f32) -> f32 {
        if !self.is_patched(dest) {
            return normal_value;
        }
        let mut sum = 0.0f32;
        for c in &self.cords {
            if c.is_active() && c.dest as u8 == dest as u8 {
                sum += signals.get(c.source) * c.amount;
            }
        }
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalled_value_used_when_unpatched_and_overridden_when_patched() {
        let mut pb = Patchbay::new();
        let sig = PatchSignals { lfo: 0.8, filter_env: 0.5, ..PatchSignals::default() };
        assert!(!pb.is_patched(PatchDest::Cutoff1In));
        assert_eq!(pb.eval(PatchDest::Cutoff1In, &sig, 0.42), 0.42);

        assert!(pb.set_cord(0, PatchCord::new(PatchSource::LfoOut, PatchDest::Cutoff1In, -0.5)));
        assert!(pb.is_patched(PatchDest::Cutoff1In));
        let v = pb.eval(PatchDest::Cutoff1In, &sig, 0.42);
        assert!((v - (-0.4)).abs() < 1e-6, "got {v}");

        // Multiple cords into the same destination sum together.
        assert!(pb.set_cord(1, PatchCord::new(PatchSource::FilterEnvOut, PatchDest::Cutoff1In, 1.0)));
        let v2 = pb.eval(PatchDest::Cutoff1In, &sig, 0.42);
        assert!((v2 - 0.1).abs() < 1e-6, "got {v2}");

        pb.clear_all();
        assert!(!pb.is_patched(PatchDest::Cutoff1In));
        assert_eq!(pb.eval(PatchDest::Cutoff1In, &sig, 0.42), 0.42);
    }
}
