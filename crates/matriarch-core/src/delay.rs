// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stereo Analog Bucket-Brigade Device (BBD) Delay wrapper delegating to [`va_dsp::bbd::BbdDelay`].
//!
//! Binds [`Calibration`] fields into [`va_dsp::bbd::BbdParams`] while preserving Matriarch's
//! `no_std`, zero-audio-thread-allocation contract.

use crate::calibration::Calibration;

/// Stereo analog BBD delay processor backed by [`va_dsp::bbd::BbdDelay`].
pub struct BbdDelay(va_dsp::bbd::BbdDelay);

impl BbdDelay {
    pub fn new(sample_rate: f32, cal: &Calibration) -> Self {
        Self(va_dsp::bbd::BbdDelay::new(sample_rate, &cal.bbd_params()))
    }

    /// The bytes its delay lines take at `sample_rate`, beside its own size.
    pub fn buffer_bytes(sample_rate: f32, cal: &Calibration) -> usize {
        let rate = if sample_rate.is_finite() { sample_rate.clamp(8_000.0, 384_000.0) } else { 48_000.0 };
        va_dsp::bbd::BbdDelay::buffer_bytes(rate, &cal.bbd_params())
    }

    /// May allocate: not for the audio thread.
    pub fn set_sample_rate(&mut self, sample_rate: f32, cal: &Calibration) {
        self.0.set_sample_rate(sample_rate, &cal.bbd_params());
    }

    /// May allocate: not for the audio thread.
    pub fn update_calibration(&mut self, cal: &Calibration) {
        self.0.update_params(&cal.bbd_params());
    }

    pub fn reset(&mut self) {
        self.0.reset();
    }

    /// Approximate wet tail amplitude for sleep detection.
    #[inline]
    pub fn tail_level(&self) -> f32 {
        self.0.tail_level()
    }

    /// Processes one stereo sample through the BBD delay.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn tick(&mut self, in_l: f32, in_r: f32, time_ms: f32, spacing: f32, feedback: f32, mix: f32, ping_pong: bool, cal: &Calibration) -> (f32, f32) {
        self.0.tick(in_l, in_r, time_ms, spacing, feedback, mix, ping_pong, &cal.bbd_params())
    }

    /// One stereo sample of the echoes alone, with each side's input, time (ms) and feedback its own.
    #[inline]
    pub fn tick_wet(&mut self, input: [f32; 2], times_ms: [f32; 2], feedback: [f32; 2], ping_pong: bool, cal: &Calibration) -> (f32, f32) {
        self.0.tick_wet(input, times_ms, feedback, ping_pong, &cal.bbd_params())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::TAU;

    #[test]
    fn the_longest_delay_lasts_as_long_at_every_rate() {
        let cal = Calibration { bbd_mod_depth_ms: 0.0, ..Calibration::default() };
        for sr in [44_100.0f32, 48_000.0, 96_000.0, 192_000.0, 384_000.0] {
            let mut d = BbdDelay::new(sr, &cal);
            for _ in 0..sr as usize {
                d.tick(0.0, 0.0, 680.0, 0.0, 0.0, 1.0, false, &cal);
            }
            let echo = (0..sr as usize).find(|&i| d.tick(if i == 0 { 0.8 } else { 0.0 }, 0.0, 680.0, 0.0, 0.0, 1.0, false, &cal).0.abs() > 0.05);
            let ms = echo.expect("an echo") as f32 / sr * 1000.0;
            assert!((ms - 680.0).abs() < 0.5, "{ms} ms at {sr} Hz");
        }
    }

    #[test]
    fn bbd_stereo_and_ping_pong_delay_echoes() {
        let cal = Calibration::default();
        let sr = 48_000.0;
        let mut d = BbdDelay::new(sr, &cal);

        let mut first_l = None;
        let mut first_r = None;
        for i in 0..8000 {
            let inp = if i == 0 { 0.8 } else { 0.0 };
            let (l, r) = d.tick(inp, inp, 30.0, 0.0, 0.6, 1.0, true, &cal);
            assert!(l.is_finite() && r.is_finite());
            if i > 10 && first_l.is_none() && l.abs() > 0.05 {
                first_l = Some(i);
            }
            if i > 10 && first_r.is_none() && r.abs() > 0.05 {
                first_r = Some(i);
            }
        }
        let fl = first_l.expect("ping-pong left echo");
        let fr = first_r.expect("ping-pong right echo");
        assert!(fr > fl + 500, "right echo ({fr}) should follow left echo ({fl}) in ping-pong");

        d.reset();
        let mut l_hit = None;
        let mut r_hit = None;
        for i in 0..8000 {
            let inp = if i == 0 { 0.8 } else { 0.0 };
            let (l, r) = d.tick(inp, inp, 40.0, 0.25, 0.4, 1.0, false, &cal);
            if i > 10 && l_hit.is_none() && l.abs() > 0.05 {
                l_hit = Some(i);
            }
            if i > 10 && r_hit.is_none() && r.abs() > 0.05 {
                r_hit = Some(i);
            }
        }
        assert!(r_hit.unwrap() > l_hit.unwrap() + 100, "spacing should offset R after L");
    }

    #[test]
    fn bbd_longer_delay_times_darken_high_frequencies_naturally() {
        let cal = Calibration { bbd_mod_depth_ms: 0.0, ..Calibration::default() };
        let sr = 48_000.0;
        let measure_hf_echo = |delay_ms: f32| {
            let mut d = BbdDelay::new(sr, &cal);
            for _ in 0..24_000 {
                d.tick(0.0, 0.0, delay_ms, 0.0, 0.0, 1.0, false, &cal);
            }
            let burst = (0.030 * sr) as usize;
            let delay_s = (delay_ms * 0.001 * sr) as usize;
            let total = delay_s * 3;
            let mut second_repeat_energy = 0.0f32;
            for i in 0..total {
                let x = if i < burst { va_dsp::math::F32::sin_(TAU * 4_000.0 * i as f32 / sr) * 0.5 } else { 0.0 };
                let (l, _) = d.tick(x, x, delay_ms, 0.0, 0.75, 1.0, false, &cal);
                if i >= delay_s * 2 && i < delay_s * 2 + burst {
                    second_repeat_energy += l * l;
                }
            }
            second_repeat_energy
        };
        let short_hf = measure_hf_echo(60.0);
        let long_hf = measure_hf_echo(520.0);
        assert!(short_hf > long_hf * 2.5, "60 ms BBD ({short_hf}) should preserve much more 4 kHz energy than 520 ms ({long_hf})");
    }

    #[test]
    fn buffer_bytes_handles_non_finite_and_huge_sample_rates() {
        let cal = Calibration::default();
        let nom = BbdDelay::buffer_bytes(48_000.0, &cal);
        let max = BbdDelay::buffer_bytes(384_000.0, &cal);
        assert_eq!(BbdDelay::buffer_bytes(f32::NAN, &cal), nom);
        assert_eq!(BbdDelay::buffer_bytes(f32::INFINITY, &cal), nom);
        assert_eq!(BbdDelay::buffer_bytes(f32::NEG_INFINITY, &cal), nom);
        assert_eq!(BbdDelay::buffer_bytes(1e30, &cal), max);
    }
}
