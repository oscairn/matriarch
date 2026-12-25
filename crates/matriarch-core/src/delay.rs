// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stereo Analog Bucket-Brigade Device (BBD) Delay (`#![no_std]`; only making it and changing its rate or calibration allocate).
//!
//! Models Matriarch's dual-channel analog BBD delay with independent L/R tap spacing,
//! Stereo / Ping-Pong feedback routing, bucket-brigade 1-pole low-pass damping, soft
//! feedback saturation, and subtle analog clock wobble.

use crate::calibration::Calibration;
use alloc::boxed::Box;
use alloc::vec;
use va_dsp::filter::OnePole;
use va_dsp::lfo::{Lfo, LfoWave};
use va_dsp::math::one_pole;
use va_dsp::saturator::tanh_approx;

/// Delay line length per channel: the power of two that holds the longest delay and its wobble at `sr`.
fn buf_len(sr: f32, cal: &Calibration) -> usize {
    (((cal.bbd_max_ms + cal.bbd_mod_depth_ms) * 0.001 * sr) as usize + 4).next_power_of_two()
}

/// Stereo analog BBD delay processor.
pub struct BbdDelay {
    buf_l: Box<[f32]>,
    buf_r: Box<[f32]>,
    write_idx: usize,
    lp_l: OnePole,
    lp_r: OnePole,
    lpf_k: f32,
    wobble_l: Lfo,
    wobble_r: Lfo,
    sr: f32,
    smooth_time_l: f32,
    smooth_time_r: f32,
    time_slew: f32,
    tail_energy: f32,
}

impl BbdDelay {
    pub fn new(sample_rate: f32, cal: &Calibration) -> Self {
        let sr = sample_rate.max(8_000.0);
        let mut wobble_l = Lfo::new(sr, 0xBBD1_0001);
        let mut wobble_r = Lfo::new(sr, 0xBBD2_0002);
        wobble_l.set_wave(LfoWave::Sine);
        wobble_r.set_wave(LfoWave::Sine);
        wobble_r.reset(0.25); // quadrature wobble between L and R BBD clocks
        let len = buf_len(sr, cal);
        let init_samples = (0.280 * sr).clamp(16.0, (len - 4) as f32);
        Self {
            buf_l: vec![0.0; len].into(),
            buf_r: vec![0.0; len].into(),
            write_idx: 0,
            lp_l: OnePole::new(),
            lp_r: OnePole::new(),
            lpf_k: one_pole(f64::from(cal.bbd_lpf_hz), f64::from(sr)),
            wobble_l,
            wobble_r,
            sr,
            smooth_time_l: init_samples,
            smooth_time_r: init_samples,
            time_slew: one_pole(12.0, f64::from(sr)),
            tail_energy: 0.0,
        }
    }

    /// The bytes its delay lines take at `sample_rate`, beside its own size.
    pub fn buffer_bytes(sample_rate: f32, cal: &Calibration) -> usize {
        2 * buf_len(sample_rate.max(8_000.0), cal) * size_of::<f32>()
    }

    /// New, silent delay lines if the rate or calibration asks for another length.
    fn fit(&mut self, cal: &Calibration) {
        let len = buf_len(self.sr, cal);
        if len != self.buf_l.len() {
            self.buf_l = vec![0.0; len].into();
            self.buf_r = vec![0.0; len].into();
            self.write_idx = 0;
        }
    }

    /// May allocate: not for the audio thread.
    pub fn set_sample_rate(&mut self, sample_rate: f32, cal: &Calibration) {
        self.sr = sample_rate.max(8_000.0);
        self.lpf_k = one_pole(f64::from(cal.bbd_lpf_hz), f64::from(self.sr));
        self.time_slew = one_pole(12.0, f64::from(self.sr));
        self.wobble_l.set_sample_rate(self.sr);
        self.wobble_r.set_sample_rate(self.sr);
        self.fit(cal);
    }

    /// May allocate: not for the audio thread.
    pub fn update_calibration(&mut self, cal: &Calibration) {
        self.fit(cal);
        self.lpf_k = one_pole(f64::from(cal.bbd_lpf_hz), f64::from(self.sr));
    }

    pub fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_idx = 0;
        self.lp_l.reset();
        self.lp_r.reset();
        self.tail_energy = 0.0;
    }

    /// Approximate wet tail amplitude for sleep detection.
    #[inline]
    pub fn tail_level(&self) -> f32 {
        self.tail_energy
    }

    #[inline]
    fn read_interp(buf: &[f32], write_idx: usize, delay_samples: f32) -> f32 {
        let d = delay_samples.clamp(1.0, (buf.len() - 2) as f32);
        let d_int = d as usize;
        let frac = d - d_int as f32;
        let mask = buf.len() - 1; // a power of two
        let i0 = write_idx.wrapping_sub(d_int) & mask;
        let i1 = i0.wrapping_sub(1) & mask;
        buf[i0] + frac * (buf[i1] - buf[i0])
    }

    /// Processes one stereo sample through the BBD delay.
    ///
    /// - `time_ms`: base delay time in ms
    /// - `spacing`: L/R tap offset in `[-0.5, +0.5]`
    /// - `feedback`: feedback amount in `[0.0, 0.98]`
    /// - `mix`: dry/wet mix in `[0.0, 1.0]`
    /// - `ping_pong`: `false` = Stereo, `true` = Ping-Pong cross-feedback
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn tick(&mut self, in_l: f32, in_r: f32, time_ms: f32, spacing: f32, feedback: f32, mix: f32, ping_pong: bool, cal: &Calibration) -> (f32, f32) {
        let base_ms = time_ms.clamp(cal.bbd_min_ms, cal.bbd_max_ms);
        let sp = spacing.clamp(-0.5, 0.5);
        let (l_ms, r_ms) = (base_ms * (1.0 - sp), base_ms * (1.0 + sp));
        let (wet_l, wet_r) = self.tick_wet([in_l, in_r], [l_ms, r_ms], [feedback; 2], ping_pong, cal);
        let m = mix.clamp(0.0, 1.0);
        let dry = 1.0 - m;
        (in_l * dry + wet_l * m, in_r * dry + wet_r * m)
    }

    /// One stereo sample of the echoes alone, with each side's input, time (ms) and feedback its own.
    #[inline]
    pub fn tick_wet(&mut self, [in_l, in_r]: [f32; 2], [l_ms, r_ms]: [f32; 2], feedback: [f32; 2], ping_pong: bool, cal: &Calibration) -> (f32, f32) {
        let l_ms = l_ms.clamp(cal.bbd_min_ms, cal.bbd_max_ms);
        let r_ms = r_ms.clamp(cal.bbd_min_ms, cal.bbd_max_ms);

        let max_s = (self.buf_l.len() - 4) as f32;
        let target_l = (l_ms * 0.001 * self.sr).clamp(2.0, max_s);
        let target_r = (r_ms * 0.001 * self.sr).clamp(2.0, max_s);

        // Smooth delay time changes for analog BBD pitch-slew behavior without zipper clicks.
        self.smooth_time_l += self.time_slew * (target_l - self.smooth_time_l);
        self.smooth_time_r += self.time_slew * (target_r - self.smooth_time_r);

        let wob_samples = cal.bbd_mod_depth_ms * 0.001 * self.sr;
        let mod_l = self.wobble_l.tick(cal.bbd_mod_rate_hz) * wob_samples;
        let mod_r = self.wobble_r.tick(cal.bbd_mod_rate_hz * 1.07) * wob_samples;

        let wet_l = Self::read_interp(&self.buf_l, self.write_idx, self.smooth_time_l + mod_l);
        let wet_r = Self::read_interp(&self.buf_r, self.write_idx, self.smooth_time_r + mod_r);

        let [fb_l, fb_r] = feedback.map(|f| f.clamp(0.0, 0.98));
        let sat = cal.bbd_feedback_sat.max(0.1);
        let inv_sat = 1.0 / sat;

        // Bucket-brigade LP damping + warm feedback saturation.
        let damp_l = self.lp_l.tick_lp(wet_l, self.lpf_k);
        let damp_r = self.lp_r.tick_lp(wet_r, self.lpf_k);

        let (write_l, write_r) = if ping_pong {
            // Ping-Pong feeds mono-summed input into Left, then bounces L -> R -> L.
            let mono_in = 0.5 * (in_l + in_r);
            let wl = tanh_approx((mono_in + damp_r * fb_r) * sat) * inv_sat;
            let wr = tanh_approx((damp_l * fb_l) * sat) * inv_sat;
            (wl, wr)
        } else {
            let wl = tanh_approx((in_l + damp_l * fb_l) * sat) * inv_sat;
            let wr = tanh_approx((in_r + damp_r * fb_r) * sat) * inv_sat;
            (wl, wr)
        };

        self.buf_l[self.write_idx] = write_l;
        self.buf_r[self.write_idx] = write_r;
        self.write_idx = (self.write_idx + 1) & (self.buf_l.len() - 1);

        let wet_peak = wet_l.abs().max(wet_r.abs());
        self.tail_energy = self.tail_energy * 0.9995 + wet_peak * 0.0005;

        (wet_l, wet_r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_delay_lasts_as_long_at_every_rate() {
        let cal = Calibration { bbd_mod_depth_ms: 0.0, ..Calibration::default() };
        for sr in [44_100.0f32, 48_000.0, 96_000.0, 192_000.0, 384_000.0] {
            let mut d = BbdDelay::new(sr, &cal);
            assert_eq!(BbdDelay::buffer_bytes(sr, &cal), 4 * (d.buf_l.len() + d.buf_r.len()));
            // Let the delay time slew to the maximum, then time an impulse.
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

        // Ping-pong: impulse on frame 0 should appear first on Left, then bounce to Right.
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

        // Stereo mode with spacing should produce different L/R echo times.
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
}
