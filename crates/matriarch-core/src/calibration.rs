// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware calibration curves & analog scaling constants for Oscairn Matriarch.
//!
//! Centralizes every analog transfer parameter (CP3 mixer overdrive, dual transistor ladder
//! response, envelope time scaling, BBD bucket-brigade damping/modulation, and subtle VCO
//! drift) so bench measurements from a physical Moog Matriarch can replace the defaults cleanly
//! without touching DSP topology.

/// Analog component calibration parameters for the Matriarch engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Calibration {
    // --- Oscillators ---
    /// Subtle static per-oscillator analog detune offsets (cents) for organic beating.
    pub osc_drift_cents: [f32; 4],
    /// Nominal oscillator output amplitude before the mixer.
    pub osc_output_scale: f32,
    /// White noise output scale before the mixer.
    pub noise_output_scale: f32,

    // --- CP3-style Mixer ---
    /// Input gain scaling where `0.5` ("noon") begins warming into asymmetric saturation.
    pub cp3_drive_scale: f32,
    /// Minimum drive applied when CP3 drive knob is at 0.
    pub cp3_base_drive: f32,
    /// Post-mixer headroom trim before entering the dual ladder filters.
    pub cp3_headroom: f32,

    // --- Dual 24 dB Transistor Ladder Filters ---
    /// Pre-filter transistor ladder drive (`1.0` = nominal, `> 1.0` = warmer saturation).
    pub ladder_drive: f32,
    /// Passband resonance gain compensation (`0.0` = classic Moog bass drop, `0.35` = Matriarch balance).
    pub ladder_comp: f32,
    /// Resonance exponent curve (`res^curve`) shaping the panel knob taper.
    pub ladder_res_curve: f32,
    /// Maximum internal resonance value (values `>= 1.0` self-oscillate).
    pub ladder_max_res: f32,
    /// Minimum and maximum filter cutoff frequencies (Hz).
    pub cutoff_min_hz: f32,
    pub cutoff_max_hz: f32,
    /// Cutoff modulation depth in octaves per unit CV (`1.0` CV = `cutoff_cv_octaves` octaves).
    pub cutoff_cv_octaves: f32,

    // --- Dual ADSR Envelopes ---
    /// Minimum and maximum envelope segment times (seconds).
    pub env_min_s: f32,
    pub env_max_s: f32,
    /// Exponential time scaling factor for attack, decay, release.
    pub env_attack_scale: f32,
    pub env_decay_scale: f32,
    pub env_release_scale: f32,

    // --- Stereo Analog BBD Delay ---
    /// Bucket-brigade low-pass damping cutoff frequency in the feedback loop (Hz).
    pub bbd_lpf_hz: f32,
    /// Subtle analog clock wobble modulation depth (milliseconds).
    pub bbd_mod_depth_ms: f32,
    /// Subtle analog clock wobble modulation rate (Hz).
    pub bbd_mod_rate_hz: f32,
    /// Feedback soft-saturation drive (`tanh_approx(x * bbd_feedback_sat) / bbd_feedback_sat`).
    pub bbd_feedback_sat: f32,
    /// Minimum and maximum BBD delay time (milliseconds).
    pub bbd_min_ms: f32,
    pub bbd_max_ms: f32,
}

impl Default for Calibration {
    fn default() -> Self {
        Self::matriarch_default()
    }
}

impl Calibration {
    /// Musical Moog Matriarch-inspired analog defaults (placeholder until physical hardware measurements).
    pub const fn matriarch_default() -> Self {
        Self {
            osc_drift_cents: [0.0, 1.4, -1.7, 2.3],
            osc_output_scale: 0.42,
            noise_output_scale: 0.38,

            cp3_drive_scale: 3.2,
            cp3_base_drive: 0.45,
            cp3_headroom: 0.85,

            ladder_drive: 1.35,
            ladder_comp: 0.25,
            ladder_res_curve: 0.85,
            ladder_max_res: 1.04,
            cutoff_min_hz: 20.0,
            cutoff_max_hz: 18_000.0,
            cutoff_cv_octaves: 5.0,

            env_min_s: 0.001,
            env_max_s: 12.0,
            env_attack_scale: 1.0,
            env_decay_scale: 1.0,
            env_release_scale: 1.0,

            bbd_lpf_hz: 3_400.0,
            bbd_mod_depth_ms: 0.35,
            bbd_mod_rate_hz: 0.42,
            bbd_feedback_sat: 1.25,
            bbd_min_ms: 15.0,
            bbd_max_ms: 680.0,
        }
    }

    /// Maps normalized resonance `[0, 1]` through the calibrated knob taper to internal ladder resonance.
    #[inline]
    pub fn map_resonance(&self, norm: f32) -> f32 {
        let r = norm.clamp(0.0, 1.0);
        if r <= 0.0 {
            return 0.0;
        }
        use va_dsp::math::F64;
        (f64::from(self.ladder_res_curve) * f64::from(r).log2_()).exp2_() as f32 * self.ladder_max_res
    }

    /// Clamps and scales an envelope segment time (seconds) with a per-stage calibration factor.
    #[inline]
    pub fn clamp_env_time(&self, seconds: f32, stage_scale: f32) -> f32 {
        (seconds * stage_scale).clamp(self.env_min_s, self.env_max_s)
    }
}
