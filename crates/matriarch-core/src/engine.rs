// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core `#![no_std]` DSP engine for Oscairn Matriarch.

use crate::calibration::Calibration;
use crate::delay::BbdDelay;
use crate::params::{FilterRouting, OscWaveform, Settings, TrigMode};
use crate::patchbay::{PatchDest, PatchSignals, Patchbay};
use va_dsp::env::Adsr;
use va_dsp::filter::{LadderFilter, LadderMode};
use va_dsp::lfo::Lfo;
use va_dsp::math::{one_pole, F32};
use va_dsp::osc::{NoiseGen, OscWave, Oscillator};
use va_dsp::saturator::FilterSaturator;
use va_dsp::tuning::{db_to_gain, midi_to_hz};

/// Maximum paraphonic voices (matching Matriarch's 4-voice paraphony).
pub const MAX_VOICES: usize = 4;

/// A note identity matching CLAP's `(id, port, channel, key)` tuple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Note {
    pub id: i32,
    pub port: i16,
    pub channel: i16,
    pub key: i16,
}

impl Note {
    pub const NONE: Self = Self { id: -1, port: -1, channel: -1, key: -1 };

    /// Wildcard match following CLAP's `-1` semantics.
    #[inline]
    pub const fn matches(self, filter: Self) -> bool {
        (filter.id < 0 || self.id == filter.id)
            && (filter.port < 0 || self.port == filter.port)
            && (filter.channel < 0 || self.channel == filter.channel)
            && (filter.key < 0 || self.key == filter.key)
    }
}

#[derive(Clone, Copy, Debug)]
struct VoiceSlot {
    note: Option<Note>,
    held: bool,
    sustained: bool,
    /// Pending host `note_end` notification once the envelope finishes.
    pending_end: bool,
    key: f32,
    tuning: f32,
    volume: f32,
    age: u64,
}

impl Default for VoiceSlot {
    fn default() -> Self {
        Self { note: None, held: false, sustained: false, pending_end: false, key: 60.0, tuning: 0.0, volume: 1.0, age: 0 }
    }
}

/// How fast a smoothed setting follows its knob (one-pole, about 5 ms).
const SMOOTH_HZ: f64 = 30.0;

/// The continuous settings followed per sample, so a knob sweep has no steps. The delay follows its time by itself.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Smoothed {
    cutoff_hz: f32,
    /// Mapped to the filters' feedback.
    res1: f32,
    res2: f32,
    delay_mix: f32,
    /// Linear.
    gain: f32,
}

impl Smoothed {
    fn of(s: &Settings, cal: &Calibration) -> Self {
        Self {
            cutoff_hz: s.cutoff_hz,
            res1: cal.map_resonance(s.resonance_1),
            res2: cal.map_resonance(s.resonance_2),
            delay_mix: s.delay_mix,
            gain: db_to_gain(s.volume_db),
        }
    }

    #[inline]
    fn follow(&mut self, to: &Self, k: f32) {
        // Arrives when it is close or f32 has no smaller step, rather than creep through denormals towards zero.
        let step = |v: &mut f32, to: f32| {
            let next = *v + k * (to - *v);
            *v = if next == *v || (to - next).abs() < 1e-6 { to } else { next };
        };
        step(&mut self.cutoff_hz, to.cutoff_hz);
        step(&mut self.res1, to.res1);
        step(&mut self.res2, to.res2);
        step(&mut self.delay_mix, to.delay_mix);
        step(&mut self.gain, to.gain);
    }
}

/// Complete `#![no_std]` semi-modular 4-voice paraphonic analog synthesizer engine.
pub struct Engine {
    sr: f32,
    settings: Settings,
    smoothed: Smoothed,
    cal: Calibration,
    patchbay: Patchbay,

    // Paraphonic voice allocator
    voices: [VoiceSlot; MAX_VOICES],
    voice_limit: usize,
    /// Notes the voice limit took, for `on_end` at the next chance.
    shed: [Option<Note>; MAX_VOICES],
    note_counter: u64,
    last_key: f32,
    last_velocity: f32,
    sustain_pedal: bool,
    pitch_bend: f32,
    mod_wheel: f32,

    // 4 Analog VCOs + Glide + Noise
    oscs: [Oscillator; 4],
    osc_pitch: [f32; 4],
    noise: NoiseGen,

    // CP3-style asymmetric mixer saturator
    cp3: FilterSaturator,

    // Dual 24 dB Transistor Ladder Filters
    filter1: LadderFilter,
    filter2: LadderFilter,

    // Dual ADSR Envelopes & Modulation LFO
    filter_env: Adsr,
    amp_env: Adsr,
    lfo: Lfo,

    // Stereo Analog BBD Delay
    delay: BbdDelay,

    // Last oscillator/noise outputs for audio-rate patchbay feedback
    last_osc_out: [f32; 4],
    last_noise_out: f32,
    // Peak tracker for sleep detection & voice loudness reporting
    out_peak: f32,
}

impl Engine {
    pub const VOICES: usize = MAX_VOICES;

    pub fn new(sample_rate: f32, settings: Settings) -> Self {
        Self::with_calibration(sample_rate, settings, Calibration::default())
    }

    pub fn with_calibration(sample_rate: f32, settings: Settings, cal: Calibration) -> Self {
        let sr = sample_rate.max(8_000.0);
        let mut filter1 = LadderFilter::new(sr);
        let mut filter2 = LadderFilter::new(sr);
        filter1.set_drive(cal.ladder_drive);
        filter1.set_compensation(cal.ladder_comp);
        filter2.set_drive(cal.ladder_drive);
        filter2.set_compensation(cal.ladder_comp);

        let mut engine = Self {
            sr,
            settings,
            smoothed: Smoothed::of(&settings, &cal),
            cal,
            patchbay: Patchbay::from_cords(settings.patch_cords),
            voices: [VoiceSlot::default(); MAX_VOICES],
            voice_limit: 0,
            shed: [None; MAX_VOICES],
            note_counter: 0,
            last_key: 60.0,
            last_velocity: 0.8,
            sustain_pedal: false,
            pitch_bend: 0.0,
            mod_wheel: 0.0,
            oscs: [Oscillator::new(sr), Oscillator::new(sr), Oscillator::new(sr), Oscillator::new(sr)],
            osc_pitch: [60.0; 4],
            noise: NoiseGen::new(0x4D41_5452),
            cp3: FilterSaturator::new(f64::from(sr)),
            filter1,
            filter2,
            filter_env: Adsr::new(sr),
            amp_env: Adsr::new(sr),
            lfo: Lfo::new(sr, 0x4C46_4F31),
            delay: BbdDelay::new(sr, &cal),
            last_osc_out: [0.0; 4],
            last_noise_out: 0.0,
            out_peak: 0.0,
        };
        engine.apply_settings();
        engine
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn calibration(&self) -> &Calibration {
        &self.cal
    }

    pub fn set_calibration(&mut self, cal: Calibration) {
        self.cal = cal;
        self.filter1.set_drive(cal.ladder_drive);
        self.filter1.set_compensation(cal.ladder_comp);
        self.filter2.set_drive(cal.ladder_drive);
        self.filter2.set_compensation(cal.ladder_comp);
        self.delay.update_calibration(&cal);
        self.apply_settings();
    }

    /// While it sounds, cutoff, resonance, delay mix and volume glide to their new values; a silent engine takes them at once.
    pub fn set(&mut self, settings: Settings) {
        if self.quiet() {
            self.smoothed = Smoothed::of(&settings, &self.cal);
        }
        self.settings = settings;
        self.patchbay.set_cords(settings.patch_cords);
        self.apply_settings();
    }

    pub fn patchbay(&self) -> &Patchbay {
        &self.patchbay
    }

    pub fn patchbay_mut(&mut self) -> &mut Patchbay {
        &mut self.patchbay
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = sample_rate.max(8_000.0);
        for osc in &mut self.oscs {
            osc.set_sample_rate(self.sr);
        }
        self.cp3.set_sample_rate(f64::from(self.sr));
        self.filter1.set_sample_rate(self.sr);
        self.filter2.set_sample_rate(self.sr);
        self.filter_env.set_sample_rate(self.sr);
        self.amp_env.set_sample_rate(self.sr);
        self.lfo.set_sample_rate(self.sr);
        self.delay.set_sample_rate(self.sr, &self.cal);
        self.apply_settings();
    }

    /// Sets host voice-budget cap (`0` = uncapped beyond paraphony mode). Notes over it end: released ones first, then
    /// the oldest. The ones that stay move to the slots in use; `on_end` hears of the others at the next render or note.
    pub fn set_voice_limit(&mut self, limit: usize) {
        self.voice_limit = limit;
        let cap = self.effective_voice_count();
        while self.voices.iter().filter(|v| v.note.is_some()).count() > cap {
            let Some(v) = self.voices.iter_mut().filter(|v| v.note.is_some()).min_by_key(|v| (v.held || v.sustained, v.age)) else { break };
            let note = core::mem::take(v).note;
            if let Some(slot) = self.shed.iter_mut().find(|s| s.is_none()) {
                *slot = note;
            }
        }
        for i in 0..cap {
            if self.voices[i].note.is_none() {
                if let Some(from) = (cap..MAX_VOICES).find(|&j| self.voices[j].note.is_some()) {
                    self.voices.swap(i, from);
                }
            }
        }
    }

    fn report_shed(&mut self, on_end: &mut impl FnMut(Note)) {
        self.shed.iter_mut().filter_map(Option::take).for_each(on_end);
    }

    fn effective_voice_count(&self) -> usize {
        let mode_voices = self.settings.paraphony.voice_count();
        if self.voice_limit > 0 {
            mode_voices.min(self.voice_limit).max(1)
        } else {
            mode_voices
        }
    }

    fn apply_settings(&mut self) {
        self.filter_env.set_params(
            self.cal.clamp_env_time(self.settings.filter_attack_s, self.cal.env_attack_scale),
            self.cal.clamp_env_time(self.settings.filter_decay_s, self.cal.env_decay_scale),
            self.settings.filter_sustain,
            self.cal.clamp_env_time(self.settings.filter_release_s, self.cal.env_release_scale),
        );
        self.amp_env.set_params(
            self.cal.clamp_env_time(self.settings.amp_attack_s, self.cal.env_attack_scale),
            self.cal.clamp_env_time(self.settings.amp_decay_s, self.cal.env_decay_scale),
            self.settings.amp_sustain,
            self.cal.clamp_env_time(self.settings.amp_release_s, self.cal.env_release_scale),
        );
        self.lfo.set_wave(self.settings.lfo_shape.to_va());
        match self.settings.filter_routing {
            FilterRouting::StereoLpLp | FilterRouting::ParallelLpLp => {
                self.filter1.set_mode(LadderMode::Lp24);
                self.filter2.set_mode(LadderMode::Lp24);
            }
            FilterRouting::SeriesHpLp => {
                self.filter1.set_mode(LadderMode::Hp24);
                self.filter2.set_mode(LadderMode::Lp24);
            }
        }
    }

    pub fn reset(&mut self) {
        self.voices = [VoiceSlot::default(); MAX_VOICES];
        self.shed = [None; MAX_VOICES];
        self.smoothed = Smoothed::of(&self.settings, &self.cal);
        self.note_counter = 0;
        self.sustain_pedal = false;
        self.pitch_bend = 0.0;
        self.mod_wheel = 0.0;
        for osc in &mut self.oscs {
            osc.reset(0.0);
        }
        self.osc_pitch = [60.0; 4];
        self.noise.reset();
        self.cp3.reset();
        self.filter1.reset();
        self.filter2.reset();
        self.filter_env.reset();
        self.amp_env.reset();
        self.lfo.reset(0.0);
        self.delay.reset();
        self.last_osc_out = [0.0; 4];
        self.last_noise_out = 0.0;
        self.out_peak = 0.0;
    }

    fn any_gated(&self) -> bool {
        self.voices.iter().any(|v| v.held || v.sustained)
    }

    /// Triggers a note-on, calling `on_end` if an existing note had to be stolen.
    pub fn note_on(&mut self, note: Note, velocity: f32, mut on_end: impl FnMut(Note)) {
        self.report_shed(&mut on_end);
        let cap = self.effective_voice_count();
        let was_gated = self.any_gated();
        let vel = velocity.clamp(0.0, 1.0);

        // Starting a new phrase from 0 held/sustained keys (even while a release tail is still
        // ringing) clears all leftover released voices so all oscillators track the newly pressed
        // key in unison instead of re-sounding pitches from the previous chord.
        if !was_gated {
            for v in &mut self.voices {
                if let Some(old) = v.note.take() {
                    on_end(old);
                }
                *v = VoiceSlot::default();
            }
        }

        // Choose slot: reuse same key if already active, else first free slot, else steal oldest.
        let slot_idx = if let Some(i) = (0..cap).find(|&i| self.voices[i].note.is_some_and(|n| n.key == note.key)) {
            i
        } else if let Some(i) = (0..cap).find(|&i| !self.voices[i].held && !self.voices[i].sustained) {
            i
        } else {
            (0..cap).min_by_key(|&i| self.voices[i].age).unwrap_or(0)
        };

        if let Some(old) = self.voices[slot_idx].note.take() {
            on_end(old);
        }

        self.note_counter += 1;
        let key_f = f32::from(note.key);
        self.voices[slot_idx] =
            VoiceSlot { note: Some(note), held: true, sustained: false, pending_end: false, key: key_f, tuning: 0.0, volume: 1.0, age: self.note_counter };
        self.last_key = key_f;
        self.last_velocity = vel;

        // If no previous note was playing and glide is off, snap oscillator pitches immediately.
        if !was_gated && self.settings.glide_s <= 1e-4 {
            self.osc_pitch = [key_f; 4];
        }

        if !was_gated || self.settings.trig_mode == TrigMode::Multi {
            self.filter_env.gate_on();
            self.amp_env.gate_on();
        }
    }

    pub fn note_off(&mut self, filter: Note, _velocity: f32) {
        for v in &mut self.voices {
            if v.held && v.note.is_some_and(|n| n.matches(filter)) {
                v.held = false;
                if self.sustain_pedal {
                    v.sustained = true;
                } else {
                    v.sustained = false;
                    v.pending_end = true;
                }
            }
        }
        if !self.any_gated() {
            self.filter_env.gate_off();
            self.amp_env.gate_off();
        }
    }

    pub fn choke(&mut self, filter: Note) {
        for v in &mut self.voices {
            if v.note.is_some_and(|n| n.matches(filter)) {
                v.held = false;
                v.sustained = false;
                v.pending_end = true;
            }
        }
        if !self.any_gated() {
            self.filter_env.reset();
            self.amp_env.reset();
        }
    }

    pub fn pedal(&mut self, value: f32) {
        let down = value >= 0.5;
        if self.sustain_pedal && !down {
            for v in &mut self.voices {
                if v.sustained {
                    v.sustained = false;
                    v.pending_end = true;
                }
            }
            if !self.any_gated() {
                self.filter_env.gate_off();
                self.amp_env.gate_off();
            }
        }
        self.sustain_pedal = down;
    }

    pub fn pitch_bend(&mut self, bend: f32) {
        self.pitch_bend = bend.clamp(-1.0, 1.0);
    }

    pub fn mod_wheel(&mut self, value: f32) {
        self.mod_wheel = value.clamp(0.0, 1.0);
    }

    pub fn set_note_tuning(&mut self, filter: Note, semitones: f32) {
        for v in &mut self.voices {
            if v.note.is_some_and(|n| n.matches(filter)) {
                v.tuning = semitones;
            }
        }
    }

    pub fn set_note_volume(&mut self, filter: Note, gain: f32) {
        for v in &mut self.voices {
            if v.note.is_some_and(|n| n.matches(filter)) {
                v.volume = gain.max(0.0);
            }
        }
    }

    /// Number of currently active paraphonic voices.
    pub fn sounding(&self) -> usize {
        if self.quiet() {
            return 0;
        }
        let n = self.voices.iter().filter(|v| v.note.is_some()).count();
        n.max(usize::from(self.amp_env.is_active()))
    }

    /// Active notes with estimated loudness for `oscairn.voice-budget`.
    pub fn active_notes(&self) -> impl Iterator<Item = (Note, f32)> + '_ {
        let loudness = self.out_peak;
        self.voices.iter().filter_map(move |v| v.note.map(|n| (n, loudness)))
    }

    /// Whether the synth (envelopes + BBD delay tail) is silent and can sleep.
    pub fn quiet(&self) -> bool {
        !self.any_gated()
            && !self.amp_env.is_active()
            && !self.patchbay.is_patched(PatchDest::VcaCvIn)
            && self.delay.tail_level() < 1e-5
            && self.out_peak < 1e-5
    }

    /// Resolves the target MIDI pitch and note volume for oscillator `osc_idx` (`0..4`) under the
    /// current paraphony mode.
    ///
    /// Distribution of `N` active voices across the 4 oscillators (matching the Moog Matriarch manual):
    /// - 1 voice (Mono, Duo, or Quad): all 4 oscillators track the single voice in unison.
    /// - 2 voices (Duo or Quad): oscillators 1+2 track voice 0; oscillators 3+4 track voice 1.
    /// - 3 voices (Quad): oscillators 1..3 track voices 0..2; oscillator 4 doubles the newest voice.
    /// - 4 voices (Quad): oscillators 1..4 track voices 0..3 independently.
    #[inline]
    fn target_osc_pitch(&self, osc_idx: usize) -> (f32, f32) {
        let cap = self.effective_voice_count();
        let mut active = [0usize; MAX_VOICES];
        let mut count = 0usize;
        for (i, v) in self.voices[..cap].iter().enumerate() {
            if v.note.is_some() {
                active[count] = i;
                count += 1;
            }
        }
        if count == 0 {
            return (self.last_key, 1.0);
        }
        let voice_idx = match count {
            1 => active[0],
            2 => active[osc_idx / 2],
            3 => {
                if osc_idx < 3 {
                    active[osc_idx]
                } else {
                    *active[..3].iter().max_by_key(|&&idx| self.voices[idx].age).unwrap_or(&active[2])
                }
            }
            _ => active[osc_idx % count],
        };
        let slot = &self.voices[voice_idx];
        (slot.key + slot.tuning, slot.volume)
    }

    /// Renders a stereo audio block into `left` and `right`, calling `on_end` for notes that finished.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32], mut on_end: impl FnMut(Note)) {
        self.report_shed(&mut on_end);
        let frames = left.len().min(right.len());
        let glide_k = if self.settings.glide_s > 1e-4 {
            // Smooth exponential portamento time constant.
            one_pole(1.0 / (self.settings.glide_s * 0.45) as f64, f64::from(self.sr))
        } else {
            1.0
        };
        let target = Smoothed::of(&self.settings, &self.cal);
        let smooth_k = one_pole(SMOOTH_HZ, f64::from(self.sr));
        let bend_st = self.pitch_bend * self.settings.pitch_bend_range;
        let vel_gain = (1.0 - self.settings.velocity_sens) + self.settings.velocity_sens * self.last_velocity;
        let kb_cv = (self.last_key - 60.0) / 12.0;

        let mut level_sum = 0.0f32;
        for o in &self.settings.osc {
            level_sum += o.level;
        }
        level_sum += self.settings.noise_level;
        let cp3_drive = self.cal.cp3_base_drive + self.settings.cp3_drive * self.cal.cp3_drive_scale + (level_sum - 1.0).max(0.0) * 1.2;
        let osc_targets = [self.target_osc_pitch(0), self.target_osc_pitch(1), self.target_osc_pitch(2), self.target_osc_pitch(3)];

        let mut block_peak = 0.0f32;

        for i in 0..frames {
            self.smoothed.follow(&target, smooth_k);
            let Smoothed { cutoff_hz, res1, res2, delay_mix, gain } = self.smoothed;
            let lfo_val = self.lfo.tick(self.settings.lfo_rate_hz);
            let f_env = self.filter_env.tick();
            let a_env = self.amp_env.tick();

            let signals = PatchSignals {
                lfo: lfo_val,
                filter_env: f_env,
                amp_env: a_env,
                kb_cv,
                kb_vel: self.last_velocity,
                mod_wheel: self.mod_wheel,
                osc: self.last_osc_out,
                noise: self.last_noise_out,
            };

            // Normalled modulation routes (overridden cleanly if patched).
            let norm_pitch = lfo_val * (self.settings.lfo_pitch_mod + self.mod_wheel * 0.5);
            let pitch_all_cv = self.patchbay.eval(PatchDest::PitchAllIn, &signals, norm_pitch);
            let osc2_pitch_cv = self.patchbay.eval(PatchDest::Osc2PitchIn, &signals, 0.0);

            let norm_pw = lfo_val * self.settings.lfo_pw_mod;
            let pw_cv = self.patchbay.eval(PatchDest::PwIn, &signals, norm_pw);
            let pw = (0.5 + pw_cv * 0.42).clamp(0.05, 0.95);
            let use_pulse = (pw - 0.5).abs() > 1e-3;

            // --- 4 Oscillators + Noise ---
            let mut osc_freqs = [0.0f32; 4];
            let mut osc_outs = [0.0f32; 4];
            let mut mix = 0.0f32;

            for o in 0..4 {
                let (target_key, note_vol) = osc_targets[o];
                self.osc_pitch[o] += glide_k * (target_key - self.osc_pitch[o]);

                let cfg = self.settings.osc[o];
                let tune_st = if o == 0 { 0.0 } else { cfg.tune_semitones };
                let extra_pitch = if o == 1 { osc2_pitch_cv * 12.0 } else { 0.0 };
                let midi =
                    self.osc_pitch[o] + cfg.octave.semitones() + tune_st + bend_st + pitch_all_cv * 2.0 + extra_pitch + self.cal.osc_drift_cents[o] * 0.01;
                let freq = midi_to_hz(midi).clamp(8.0, 0.45 * self.sr);
                osc_freqs[o] = freq;

                let (va_wave, invert) = match cfg.waveform {
                    OscWaveform::Triangle => (OscWave::Triangle, false),
                    OscWaveform::Saw => (OscWave::Saw, false),
                    OscWaveform::RevSaw => (OscWave::Saw, true),
                    OscWaveform::Square => (if use_pulse { OscWave::Pulse } else { OscWave::Square }, false),
                };
                self.oscs[o].set_wave(va_wave);

                let raw = if o > 0 && cfg.hard_sync {
                    let master_f = osc_freqs[o - 1].max(8.0);
                    let ratio = (freq / master_f).max(1.0);
                    self.oscs[o].tick_sync(master_f, ratio, pw)
                } else {
                    self.oscs[o].tick(freq, pw, 0.0)
                };
                let y = if invert { -raw } else { raw };
                osc_outs[o] = y;
                mix += y * cfg.level * note_vol * self.cal.osc_output_scale;
            }

            let noise_y = self.noise.tick_white();
            mix += noise_y * self.settings.noise_level * self.cal.noise_output_scale;

            self.last_osc_out = osc_outs;
            self.last_noise_out = noise_y;

            // --- CP3-style Mixer Saturation ---
            let cp3_out = self.cp3.tick(mix, cp3_drive) * self.cal.cp3_headroom;

            // --- Dual 24 dB Ladder Filters ---
            let norm_cut = f_env * self.settings.filter_env_amount + lfo_val * self.settings.lfo_cutoff_mod * 0.5;
            let cut1_cv = self.patchbay.eval(PatchDest::Cutoff1In, &signals, norm_cut);
            let cut2_cv = self.patchbay.eval(PatchDest::Cutoff2In, &signals, norm_cut);

            let kb_oct = kb_cv * self.settings.kb_track;
            let f1_hz = (cutoff_hz * (kb_oct + cut1_cv * self.cal.cutoff_cv_octaves).exp2_()).clamp(self.cal.cutoff_min_hz, self.cal.cutoff_max_hz);
            let f2_hz = (cutoff_hz * (kb_oct + self.settings.filter_spacing_st * (1.0 / 12.0) + cut2_cv * self.cal.cutoff_cv_octaves).exp2_())
                .clamp(self.cal.cutoff_min_hz, self.cal.cutoff_max_hz);

            let (filt_l, filt_r) = match self.settings.filter_routing {
                FilterRouting::StereoLpLp => {
                    let y1 = self.filter1.tick(cp3_out, f1_hz, res1);
                    let y2 = self.filter2.tick(cp3_out, f2_hz, res2);
                    (y1, y2)
                }
                FilterRouting::SeriesHpLp => {
                    let mid = self.filter1.tick(cp3_out, f1_hz, res1);
                    let y = self.filter2.tick(mid, f2_hz, res2);
                    (y, y)
                }
                FilterRouting::ParallelLpLp => {
                    let y1 = self.filter1.tick(cp3_out, f1_hz, res1);
                    let y2 = self.filter2.tick(cp3_out, f2_hz, res2);
                    (0.65 * y1 + 0.35 * y2, 0.35 * y1 + 0.65 * y2)
                }
            };

            // --- Stereo VCA ---
            let norm_vca = a_env * vel_gain;
            let vca_cv = self.patchbay.eval(PatchDest::VcaCvIn, &signals, norm_vca).clamp(0.0, 2.0);
            let vca_l = filt_l * vca_cv;
            let vca_r = filt_r * vca_cv;

            // --- Stereo Analog BBD Delay ---
            let dt_cv = self.patchbay.eval(PatchDest::DelayTimeIn, &signals, 0.0);
            let fb_cv = self.patchbay.eval(PatchDest::DelayFeedbackIn, &signals, 0.0);
            let delay_time = self.settings.delay_time_ms * (dt_cv.clamp(-1.0, 1.0) * 1.5).exp2_();
            let delay_fb = (self.settings.delay_feedback + fb_cv * 0.5).clamp(0.0, 0.98);

            let (del_l, del_r) =
                self.delay.tick(vca_l, vca_r, delay_time, self.settings.delay_spacing, delay_fb, delay_mix, self.settings.delay_ping_pong, &self.cal);

            let out_l = del_l * gain;
            let out_r = del_r * gain;
            left[i] = out_l;
            right[i] = out_r;
            block_peak = block_peak.max(out_l.abs().max(out_r.abs()));
        }

        self.out_peak = block_peak;

        // Emit note_end for released notes once the Amp EG finishes (or immediately if no note is held and amp is idle).
        if !self.amp_env.is_active() {
            for v in &mut self.voices {
                if v.pending_end {
                    v.pending_end = false;
                    if let Some(n) = v.note.take() {
                        on_end(n);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::ParaphonyMode;
    use crate::patchbay::{PatchCord, PatchSource};

    fn note(id: i32, key: i16) -> Note {
        Note { id, port: 0, channel: 0, key }
    }

    #[test]
    fn paraphony_1_2_4_voice_allocation_and_stealing() {
        for mode in [ParaphonyMode::Mono, ParaphonyMode::Duo, ParaphonyMode::Quad] {
            let s = Settings { paraphony: mode, delay_mix: 0.0, ..Settings::default() };
            let mut eng = Engine::new(48_000.0, s);
            let mut stolen = 0usize;
            for k in 0..5 {
                eng.note_on(note(k, 60 + k as i16), 0.8, |_| stolen += 1);
            }
            assert_eq!(stolen, 5 - mode.voice_count(), "{mode:?} should steal excess notes");

            let mut l = [0.0f32; 256];
            let mut r = [0.0f32; 256];
            eng.render(&mut l, &mut r, |_| {});
            let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, &x| m.max(x.abs()));
            assert!(peak > 0.01 && peak.is_finite(), "{mode:?} peak={peak}");
        }
    }

    #[test]
    fn a_lowered_voice_limit_ends_the_notes_over_it() {
        extern crate std;
        use std::vec::Vec;
        let (mut l, mut r) = ([0.0f32; 256], [0.0f32; 256]);
        let mut eng = Engine::new(48_000.0, Settings { paraphony: ParaphonyMode::Quad, delay_mix: 0.0, ..Settings::default() });
        for k in 0..4 {
            eng.note_on(note(k, 60 + k as i16), 0.8, |_| {});
        }
        eng.render(&mut l, &mut r, |_| {});
        // The newest note is released: it goes first, then the oldest.
        eng.note_off(note(3, 63), 0.0);
        eng.set_voice_limit(2);
        assert_eq!(eng.sounding(), 2);
        let mut ended = Vec::new();
        eng.render(&mut l, &mut r, |n| ended.push(n.id));
        ended.sort_unstable();
        assert_eq!(ended, [0, 3]);
        eng.set_voice_limit(1);
        assert_eq!(eng.active_notes().map(|(n, _)| n.id).collect::<Vec<_>>(), [2]);
        assert_eq!(eng.target_osc_pitch(3).0, 62.0, "the note that stays has the oscillators");
        // A note tells of what was shed before it, and the limit still holds.
        ended.clear();
        eng.note_on(note(4, 70), 0.8, |n| ended.push(n.id));
        assert_eq!(ended, [1, 2]);
        eng.render(&mut l, &mut r, |n| ended.push(n.id));
        assert_eq!((ended.len(), eng.sounding()), (2, 1));
        assert!(l.iter().any(|x| x.abs() > 0.01), "it still sounds");
        // Raising the limit takes nothing.
        eng.set_voice_limit(0);
        assert_eq!(eng.sounding(), 1);
    }

    #[test]
    fn knobs_glide_while_it_sounds_and_jump_while_it_is_silent() {
        let low = Settings { cutoff_hz: 200.0, resonance_1: 0.1, resonance_2: 0.1, delay_mix: 0.0, volume_db: -40.0, ..Settings::default() };
        let high = Settings { cutoff_hz: 9000.0, resonance_1: 0.8, resonance_2: 0.8, delay_mix: 0.9, volume_db: 0.0, ..low };
        let values = |s: Smoothed| [s.cutoff_hz, s.res1, s.res2, s.delay_mix, s.gain];
        let mut eng = Engine::new(48_000.0, Settings::default());
        for (from, to) in [(low, high), (high, low)] {
            eng.reset();
            eng.set(from);
            let (a, b) = (values(Smoothed::of(&from, &eng.cal)), values(Smoothed::of(&to, &eng.cal)));
            assert_eq!(values(eng.smoothed), a, "a silent engine takes them at once");
            eng.note_on(note(1, 60), 0.8, |_| {});
            let (mut l, mut r) = ([0.0f32; 1], [0.0f32; 1]);
            for _ in 0..4800 {
                eng.render(&mut l, &mut r, |_| {});
            }
            eng.set(to);
            let mut last = values(eng.smoothed);
            assert_eq!(last, a);
            for _ in 0..4800 {
                eng.render(&mut l, &mut r, |_| {});
                let now = values(eng.smoothed);
                for i in 0..5 {
                    assert!((now[i] - last[i]).abs() <= 0.005 * (b[i] - a[i]).abs(), "value {i} steps from {} to {}", last[i], now[i]);
                }
                last = now;
            }
            assert_eq!(last, b, "they arrive within 100 ms");
        }
    }

    #[test]
    fn all_three_dual_filter_modes_produce_distinct_finite_output() {
        let mut results = [([0.0f32; 256], [0.0f32; 256]); 3];
        let modes = [FilterRouting::StereoLpLp, FilterRouting::SeriesHpLp, FilterRouting::ParallelLpLp];
        let mut eng = Engine::new(48_000.0, Settings::default());
        for (idx, routing) in modes.iter().enumerate() {
            let s = Settings { filter_routing: *routing, cutoff_hz: 300.0, filter_spacing_st: 24.0, delay_mix: 0.0, ..Settings::default() };
            eng.reset();
            eng.set(s);
            eng.note_on(note(1, 60), 0.9, |_| {});
            eng.render(&mut results[idx].0, &mut results[idx].1, |_| {});
            let peak = results[idx].0.iter().chain(results[idx].1.iter()).fold(0.0f32, |m, &x| m.max(x.abs()));
            assert!(peak > 0.01 && peak.is_finite(), "{routing:?} peak={peak}");
        }
        // Stereo LP/LP with +24st spacing should have L != R.
        let stereo_diff: f32 = results[0].0.iter().zip(results[0].1.iter()).map(|(a, b)| (a - b).abs()).sum();
        assert!(stereo_diff > 0.5, "Stereo LP/LP spacing should create L/R difference");

        // Series HP/LP should have identical L and R (before delay).
        let series_diff: f32 = results[1].0.iter().zip(results[1].1.iter()).map(|(a, b)| (a - b).abs()).sum();
        assert!(series_diff < 1e-6, "Series HP/LP should be dual-mono before delay");
    }

    #[test]
    fn patchbay_vca_override_opens_vca_without_note_gate() {
        let mut s = Settings { delay_mix: 0.0, ..Settings::default() };
        // Patch ModWheel -> VcaCvIn to override normalled Amp EG!
        s.patch_cords[0] = PatchCord::new(PatchSource::ModWheel, PatchDest::VcaCvIn, 1.0);
        let mut eng = Engine::new(48_000.0, s);
        eng.mod_wheel(0.9);
        let mut l = [0.0f32; 256];
        let mut r = [0.0f32; 256];
        eng.render(&mut l, &mut r, |_| {});
        let peak = l.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(peak > 0.05, "VcaCvIn patch should drone without note-on (peak={peak})");
    }

    fn osc_targets(eng: &Engine) -> [f32; 4] {
        [eng.target_osc_pitch(0).0, eng.target_osc_pitch(1).0, eng.target_osc_pitch(2).0, eng.target_osc_pitch(3).0]
    }

    /// Hann-windowed single-frequency DFT magnitude (used to verify only expected pitches sound).
    fn dft_mag(samples: &[f32], sr: f32, freq_hz: f32) -> f32 {
        let n = samples.len() as f64;
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        let w = core::f64::consts::TAU * f64::from(freq_hz) / f64::from(sr);
        for (i, &x) in samples.iter().enumerate() {
            let hann = 0.5 * (1.0 - (core::f64::consts::TAU * i as f64 / n).cos());
            let phase = w * i as f64;
            let xw = f64::from(x) * hann;
            re += xw * phase.cos();
            im -= xw * phase.sin();
        }
        (re * re + im * im).sqrt() as f32 / samples.len() as f32
    }

    #[test]
    fn quad_single_note_after_chord_release_tail_assigns_all_oscs_to_new_note() {
        extern crate std;
        use crate::params::OscSettings;
        use std::vec::Vec;

        let sr = 48_000.0;
        let mut osc = [OscSettings::default(); 4];
        for o in &mut osc {
            o.waveform = OscWaveform::Triangle;
            o.level = 0.5;
            o.tune_semitones = 0.0;
        }
        let s = Settings {
            paraphony: ParaphonyMode::Quad,
            glide_s: 0.0,
            osc,
            cutoff_hz: 12_000.0,
            resonance_1: 0.0,
            resonance_2: 0.0,
            amp_attack_s: 0.001,
            amp_release_s: 2.0,
            filter_release_s: 2.0,
            delay_mix: 0.0,
            ..Settings::default()
        };
        let cal = Calibration { osc_drift_cents: [0.0; 4], ..Calibration::default() };
        let mut eng = Engine::with_calibration(sr, s, cal);
        let (mut l, mut r) = ([0.0f32; 256], [0.0f32; 256]);

        // Play a 4-note chord (C4-E4-G4-B4).
        let chord = [(1, 60), (2, 64), (3, 67), (4, 71)];
        for &(id, key) in &chord {
            eng.note_on(note(id, key), 0.8, |_| {});
        }
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 64.0, 67.0, 71.0]);
        assert_eq!(eng.osc_pitch, [60.0, 64.0, 67.0, 71.0]);

        // Release all 4 keys; release tail must still ring with all 4 chord pitches.
        for &(id, key) in &chord {
            eng.note_off(note(id, key), 0.0);
        }
        let mut tail_ended = Vec::new();
        eng.render(&mut l, &mut r, |n| tail_ended.push(n.id));
        assert!(eng.amp_env.is_active(), "release tail should still be active");
        assert!(tail_ended.is_empty(), "released notes should wait while tail rings");
        assert_eq!(osc_targets(&eng), [60.0, 64.0, 67.0, 71.0]);
        assert_eq!(eng.osc_pitch, [60.0, 64.0, 67.0, 71.0]);

        // Press a single new note (D4 = 62) before the release tail dies out.
        let mut ended = Vec::new();
        eng.note_on(note(5, 62), 0.8, |n| ended.push(n.id));
        ended.sort_unstable();
        assert_eq!(ended, [1, 2, 3, 4], "all 4 previous chord notes must end");
        assert_eq!(osc_targets(&eng), [62.0, 62.0, 62.0, 62.0]);
        assert_eq!(eng.osc_pitch, [62.0, 62.0, 62.0, 62.0]);

        // Render enough audio (~170 ms) to verify only D4 sounds and zero old chord pitches remain.
        let mut buf_l = std::vec![0.0f32; 8192];
        let mut buf_r = std::vec![0.0f32; 8192];
        eng.render(&mut buf_l, &mut buf_r, |_| {});
        assert_eq!(eng.osc_pitch, [62.0, 62.0, 62.0, 62.0]);
        assert_eq!(eng.sounding(), 1);

        let analysis = &buf_l[1024..];
        let d4_mag = dft_mag(analysis, sr, midi_to_hz(62.0));
        assert!(d4_mag > 0.01, "new single note D4 should sound strongly (mag={d4_mag})");
        for &old_key in &[60.0f32, 64.0, 67.0, 71.0] {
            let old_mag = dft_mag(analysis, sr, midi_to_hz(old_key));
            assert!(old_mag < d4_mag * 0.02, "old chord key {old_key} must not re-sound (old_mag={old_mag}, d4_mag={d4_mag})");
        }

        // Also verify re-pressing a key that was in the old chord (C4 = 60) after releasing a chord.
        eng.note_off(note(5, 62), 0.0);
        for &(id, key) in &[(10, 60), (11, 64), (12, 67), (13, 71)] {
            eng.note_on(note(id, key), 0.8, |_| {});
        }
        eng.render(&mut l, &mut r, |_| {});
        for &(id, key) in &[(10, 60), (11, 64), (12, 67), (13, 71)] {
            eng.note_off(note(id, key), 0.0);
        }
        eng.render(&mut l, &mut r, |_| {});
        assert!(eng.amp_env.is_active());
        ended.clear();
        eng.note_on(note(14, 60), 0.8, |n| ended.push(n.id));
        ended.sort_unstable();
        assert_eq!(ended, [10, 11, 12, 13]);
        assert_eq!(osc_targets(&eng), [60.0, 60.0, 60.0, 60.0]);
        assert_eq!(eng.osc_pitch, [60.0, 60.0, 60.0, 60.0]);
    }

    #[test]
    fn quad_single_note_after_chord_release_with_glide_converges_all_oscs() {
        let sr = 48_000.0;
        let s = Settings { paraphony: ParaphonyMode::Quad, glide_s: 0.05, amp_release_s: 2.0, delay_mix: 0.0, ..Settings::default() };
        let mut eng = Engine::new(sr, s);
        let (mut l, mut r) = ([0.0f32; 4096], [0.0f32; 4096]);

        for (id, key) in [(1, 60), (2, 64), (3, 67), (4, 71)] {
            eng.note_on(note(id, key), 0.8, |_| {});
        }
        for _ in 0..4 {
            eng.render(&mut l, &mut r, |_| {});
        }
        for (id, key) in [(1, 60), (2, 64), (3, 67), (4, 71)] {
            eng.note_off(note(id, key), 0.0);
        }
        eng.render(&mut l, &mut r, |_| {});
        assert!(eng.amp_env.is_active());

        eng.note_on(note(5, 62), 0.8, |_| {});
        assert_eq!(osc_targets(&eng), [62.0, 62.0, 62.0, 62.0]);
        for _ in 0..4 {
            eng.render(&mut l, &mut r, |_| {});
        }
        for (o, &p) in eng.osc_pitch.iter().enumerate() {
            assert!((p - 62.0).abs() < 0.01, "osc {o} should glide to 62.0, got {p}");
        }
    }

    #[test]
    fn duo_single_note_after_two_note_release_tail_assigns_all_oscs_to_new_note() {
        extern crate std;
        use std::vec::Vec;

        let s = Settings { paraphony: ParaphonyMode::Duo, glide_s: 0.0, amp_release_s: 2.0, delay_mix: 0.0, ..Settings::default() };
        let mut eng = Engine::new(48_000.0, s);
        let (mut l, mut r) = ([0.0f32; 256], [0.0f32; 256]);

        // 1 held note -> all 4 oscillators in unison.
        eng.note_on(note(1, 60), 0.8, |_| {});
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 60.0, 60.0, 60.0]);

        // 2 held notes -> oscs 1+2 on 60, oscs 3+4 on 67.
        eng.note_on(note(2, 67), 0.8, |_| {});
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 60.0, 67.0, 67.0]);
        assert_eq!(eng.osc_pitch, [60.0, 60.0, 67.0, 67.0]);

        // Release both -> release tail preserves both pitches.
        eng.note_off(note(1, 60), 0.0);
        eng.note_off(note(2, 67), 0.0);
        eng.render(&mut l, &mut r, |_| {});
        assert!(eng.amp_env.is_active());
        assert_eq!(osc_targets(&eng), [60.0, 60.0, 67.0, 67.0]);

        // Press 1 new note during release tail -> all 4 oscillators snap to 64.
        let mut ended = Vec::new();
        eng.note_on(note(3, 64), 0.8, |n| ended.push(n.id));
        ended.sort_unstable();
        assert_eq!(ended, [1, 2]);
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [64.0, 64.0, 64.0, 64.0]);
        assert_eq!(eng.osc_pitch, [64.0, 64.0, 64.0, 64.0]);
    }

    #[test]
    fn quad_chord_building_distributes_1_2_3_4_held_notes() {
        let s = Settings { paraphony: ParaphonyMode::Quad, glide_s: 0.0, delay_mix: 0.0, ..Settings::default() };
        let mut eng = Engine::new(48_000.0, s);
        let (mut l, mut r) = ([0.0f32; 64], [0.0f32; 64]);

        eng.note_on(note(1, 60), 0.8, |_| {});
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 60.0, 60.0, 60.0]);
        assert_eq!(eng.osc_pitch, [60.0, 60.0, 60.0, 60.0]);

        eng.note_on(note(2, 64), 0.8, |_| {});
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 60.0, 64.0, 64.0]);
        assert_eq!(eng.osc_pitch, [60.0, 60.0, 64.0, 64.0]);

        eng.note_on(note(3, 67), 0.8, |_| {});
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 64.0, 67.0, 67.0]);
        assert_eq!(eng.osc_pitch, [60.0, 64.0, 67.0, 67.0]);

        eng.note_on(note(4, 71), 0.8, |_| {});
        eng.render(&mut l, &mut r, |_| {});
        assert_eq!(osc_targets(&eng), [60.0, 64.0, 67.0, 71.0]);
        assert_eq!(eng.osc_pitch, [60.0, 64.0, 67.0, 71.0]);
    }
}
