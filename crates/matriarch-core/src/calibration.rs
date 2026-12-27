// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hardware calibration curves & analog scaling constants for Oscairn Matriarch.
//!
//! Centralizes every analog transfer parameter (CP3 mixer asymmetric overdrive, dual transistor
//! ladder response & component tolerances, envelope time scaling, MN3005 BBD bucket-brigade
//! clock-dependent damping/compander/modulation, and VCO static + thermal pitch drift) so bench
//! measurements from a physical Moog Matriarch can replace the defaults cleanly without touching
//! DSP topology.

use va_dsp::bbd::BbdParams;
use va_dsp::cp3::Cp3Params;

/// Analog component calibration parameters for the Matriarch engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Calibration {
    // --- Oscillators ---
    /// Subtle static per-oscillator analog detune offsets (cents) for organic beating.
    pub osc_drift_cents: [f32; 4],
    /// Slow organic thermal pitch wander depth per oscillator (±cents, deterministic).
    pub osc_thermal_drift_cents: f32,
    /// Nominal oscillator output amplitude before the mixer.
    pub osc_output_scale: f32,
    /// White noise output scale before the mixer.
    pub noise_output_scale: f32,

    // --- CP3-style Asymmetric Transistor Mixer ---
    /// Input gain scaling where `0.5` ("noon") begins warming into asymmetric saturation.
    pub cp3_drive_scale: f32,
    /// Minimum drive applied when CP3 drive knob is at 0.
    pub cp3_base_drive: f32,
    /// Post-mixer headroom trim before entering the dual ladder filters.
    pub cp3_headroom: f32,
    /// Positive-rail saturation curvature (smaller = higher positive headroom).
    pub cp3_asym_pos: f32,
    /// Negative-rail saturation curvature (larger = earlier negative compression, rich 2nd harmonic).
    pub cp3_asym_neg: f32,
    /// Output normalization slope against drive (`0.0..=1.0`).
    pub cp3_makeup_slope: f32,

    // --- Dual 24 dB Transistor Ladder Filters ---
    /// Pre-filter transistor ladder drive (`1.0` = nominal, `> 1.0` = warmer saturation).
    pub ladder_drive: f32,
    /// Passband resonance gain compensation (`0.0` = classic Moog bass drop, `0.28` = Matriarch balance).
    pub ladder_comp: f32,
    /// Per-stage transistor thermal saturation scale inside the 4-pole ladder loop.
    pub ladder_stage_sat: f32,
    /// Feedback-path transistor saturation scale for singing self-oscillation.
    pub ladder_fb_sat: f32,
    /// Resonance exponent curve (`(r/p)^curve`) below the self-oscillation knee.
    pub ladder_res_curve: f32,
    /// Panel knob position `[0, 1]` where smooth self-oscillation begins (typically `0.75`).
    pub ladder_self_osc_point: f32,
    /// Maximum internal resonance value (values `>= 1.0` self-oscillate).
    pub ladder_max_res: f32,
    /// Subtle per-filter analog cutoff component tolerance multipliers `[VCF1, VCF2]`.
    pub filter_cutoff_tol: [f32; 2],
    /// Subtle per-filter analog resonance component tolerance multipliers `[VCF1, VCF2]`.
    pub filter_res_tol: [f32; 2],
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

    // --- Stereo Analog BBD Delay (MN3005) ---
    /// Nominal bucket-brigade low-pass damping cutoff frequency (Hz) at medium delay times.
    pub bbd_lpf_hz: f32,
    /// Clock-rate bandwidth product (`Hz * ms`): `fc = clamp(bbd_clock_bw_hz_ms / delay_ms, min, max)`.
    pub bbd_clock_bw_hz_ms: f32,
    /// Minimum BBD anti-aliasing/reconstruction LP cutoff at longest delay times (Hz).
    pub bbd_lpf_min_hz: f32,
    /// Maximum BBD anti-aliasing/reconstruction LP cutoff at shortest delay times (Hz).
    pub bbd_lpf_max_hz: f32,
    /// High-pass cutoff in the BBD feedback loop (Hz) to prevent low-end mud buildup.
    pub bbd_hpf_hz: f32,
    /// First-echo analog darkening blend (`0.0` = unfiltered tap 1, `1.0` = full 1-pole LP on tap 1).
    pub bbd_first_echo_damp: f32,
    /// Subtle analog clock wobble modulation depth (milliseconds).
    pub bbd_mod_depth_ms: f32,
    /// Subtle analog clock wobble modulation rate (Hz).
    pub bbd_mod_rate_hz: f32,
    /// Subtle secondary organic clock jitter depth (milliseconds; scaled to 0 if `bbd_mod_depth_ms == 0`).
    pub bbd_jitter_depth_ms: f32,
    /// Feedback compander soft-saturation drive.
    pub bbd_feedback_sat: f32,
    /// Subtle asymmetric compander warmth in the BBD feedback path (`0.0..=0.4`).
    pub bbd_compander_asym: f32,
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
            osc_drift_cents: [0.0, 1.3, -1.6, 2.1],
            osc_thermal_drift_cents: 1.15,
            osc_output_scale: 0.42,
            noise_output_scale: 0.38,

            cp3_drive_scale: 3.0,
            cp3_base_drive: 0.55,
            cp3_headroom: 0.82,
            cp3_asym_pos: 0.80,
            cp3_asym_neg: 1.32,
            cp3_makeup_slope: 0.48,

            ladder_drive: 1.35,
            ladder_comp: 0.28,
            ladder_stage_sat: 0.65,
            ladder_fb_sat: 0.72,
            ladder_res_curve: 0.82,
            ladder_self_osc_point: 0.75,
            ladder_max_res: 1.09,
            filter_cutoff_tol: [0.992, 1.008],
            filter_res_tol: [0.991, 1.009],
            cutoff_min_hz: 20.0,
            cutoff_max_hz: 18_000.0,
            cutoff_cv_octaves: 5.0,

            env_min_s: 0.001,
            env_max_s: 12.0,
            env_attack_scale: 1.0,
            env_decay_scale: 1.0,
            env_release_scale: 1.0,

            bbd_lpf_hz: 3_400.0,
            bbd_clock_bw_hz_ms: 920_000.0,
            bbd_lpf_min_hz: 1_250.0,
            bbd_lpf_max_hz: 7_200.0,
            bbd_hpf_hz: 75.0,
            bbd_first_echo_damp: 0.35,
            bbd_mod_depth_ms: 0.35,
            bbd_mod_rate_hz: 0.42,
            bbd_jitter_depth_ms: 0.06,
            bbd_feedback_sat: 1.35,
            bbd_compander_asym: 0.14,
            bbd_min_ms: 15.0,
            bbd_max_ms: 680.0,
        }
    }

    /// Extracts [`Cp3Params`] for the CP3 asymmetric transistor mixer.
    #[inline]
    pub const fn cp3_params(&self) -> Cp3Params {
        Cp3Params { asym_pos: self.cp3_asym_pos, asym_neg: self.cp3_asym_neg, makeup_slope: self.cp3_makeup_slope }
    }

    /// Extracts [`BbdParams`] for the stereo MN3005 analog BBD delay.
    #[inline]
    pub const fn bbd_params(&self) -> BbdParams {
        BbdParams {
            clock_bw_hz_ms: self.bbd_clock_bw_hz_ms,
            lpf_min_hz: self.bbd_lpf_min_hz,
            lpf_max_hz: self.bbd_lpf_max_hz,
            hpf_hz: self.bbd_hpf_hz,
            first_echo_damp: self.bbd_first_echo_damp,
            mod_depth_ms: self.bbd_mod_depth_ms,
            mod_rate_hz: self.bbd_mod_rate_hz,
            jitter_depth_ms: self.bbd_jitter_depth_ms,
            feedback_sat: self.bbd_feedback_sat,
            compander_asym: self.bbd_compander_asym,
            min_ms: self.bbd_min_ms,
            max_ms: self.bbd_max_ms,
        }
    }

    /// Maps normalized resonance `[0, 1]` through the calibrated knob taper to internal ladder
    /// resonance, crossing smoothly into musical self-oscillation above `ladder_self_osc_point`
    /// (~75% knob travel).
    #[inline]
    pub fn map_resonance(&self, norm: f32) -> f32 {
        let r = norm.clamp(0.0, 1.0);
        if r <= 0.0 {
            return 0.0;
        }
        let knee = self.ladder_self_osc_point.clamp(0.25, 0.95);
        const KNEE_RES: f32 = 0.985;
        if r <= knee {
            use va_dsp::math::F64;
            let u = r / knee;
            (f64::from(self.ladder_res_curve) * f64::from(u).log2_()).exp2_() as f32 * KNEE_RES
        } else {
            let t = (r - knee) / (1.0 - knee);
            let max_r = self.ladder_max_res.max(KNEE_RES);
            KNEE_RES + t * (max_r - KNEE_RES)
        }
    }

    /// Clamps and scales an envelope segment time (seconds) with a per-stage calibration factor.
    #[inline]
    pub fn clamp_env_time(&self, seconds: f32, stage_scale: f32) -> f32 {
        (seconds * stage_scale).clamp(self.env_min_s, self.env_max_s)
    }
}
