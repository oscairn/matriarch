// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core `#![no_std]` DSP engine for Oscairn Matriarch.

use crate::arp::{Arp, ArpControl, Hit, ARP_KEYS};
use crate::calibration::Calibration;
use crate::delay::BbdDelay;
use crate::jacks::{attenuate, JackIn, JackOut, Routing, Volts};
use crate::params::{
    ArpSource, FilterRouting, LfoShape, OscWaveform, Panel, PitchAssign, Settings, TrigMode, VcaMode, ARP_DIVISIONS, HPF_SWEEP, LFO_MAX_HZ, LFO_RANGES,
    UTIL_LFO_MAX_HZ, UTIL_LFO_SWEEP,
};
use crate::patchbay::{PatchDest, PatchSignals, Patchbay};
use crate::seq::{Sequencer, TapTempo};
use va_dsp::cp3::Cp3Mixer;
use va_dsp::drift::AnalogDrift;
use va_dsp::env::{Adsr, EnvStage};
use va_dsp::filter::{LadderMode, OnePole};
use va_dsp::ladder::AnalogLadder;
use va_dsp::lfo::Lfo;
use va_dsp::math::{one_pole, F32};
use va_dsp::osc::{NoiseGen, OscWave, Oscillator};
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

    /// A note of the engine's own (the arpeggiator's, or one kept sounding for a drone), which the host never hears of.
    const fn own(key: i16) -> Self {
        Self { id: -1, port: -2, channel: -2, key }
    }

    const fn is_own(self) -> bool {
        self.port == -2
    }
}

/// `on_end` for the host's notes only.
fn of_host(mut on_end: impl FnMut(Note)) -> impl FnMut(Note) {
    move |n| {
        if !n.is_own() {
            on_end(n);
        }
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

/// Jack levels in volts: audio and LFO peaks, envelopes at full, and what a sync or trigger input takes as high.
const AUDIO_V: f32 = 5.0;
const ENV_V: f32 = 8.0;
const NOISE_V: f32 = 8.0;
const GATE_V: f32 = 5.0;
const LFO_SYNC_V: f32 = 2.5;
const TRIGGER_V: f32 = 2.3;
const CLOCK_V: f32 = 3.6;
/// An arpeggiator On/Off voltage under this stops it.
const STOP_V: f32 = 1.0;
/// The narrow pulse's width. The manual gives none: an estimate.
const NARROW_WIDTH: f32 = 0.15;
/// The linear FM inputs' AC coupling. The manual gives no corner: an estimate.
const FM_COUPLING_HZ: f64 = 5.0;
/// The synced delay's divisions, in beats, over its time knob.
const DELAY_DIVISIONS: [f32; 12] = [0.125, 1.0 / 6.0, 0.25, 1.0 / 3.0, 0.375, 0.5, 2.0 / 3.0, 0.75, 1.0, 4.0 / 3.0, 1.5, 2.0];

/// A gate or trigger input: whether it is high and has just risen.
#[derive(Clone, Copy, Debug, Default)]
struct Edge {
    high: bool,
    rose: bool,
}

impl Edge {
    #[inline]
    fn follow(&mut self, volts: f32, threshold: f32) -> Self {
        let high = volts > threshold;
        *self = Self { high, rose: high && !self.high };
        *self
    }
}

/// What only the panel's later controls and cables use.
#[derive(Clone, Copy, Debug)]
struct Modular {
    routing: Routing,
    volts: Volts,
    arp: Arp,
    arp_running: bool,
    /// The last key and velocity played on the keyboard; the arpeggiator's are the engine's `last_key`, `last_velocity`.
    kb_key: f32,
    kb_velocity: f32,
    aftertouch: f32,
    expression: f32,
    /// The LFO's place in its cycle, beside the one its generator keeps to itself.
    lfo_phase: f32,
    lfo_sync: Edge,
    /// The sampled noise, and the one before it.
    held: [f32; 2],
    staircase: f32,
    util_phase: f32,
    hpf: OnePole,
    fm_coupling: [OnePole; 4],
    /// The filter envelope's gate and trigger inputs, then the amp envelope's.
    env_edges: [[Edge; 2]; 2],
    delay_sync: Edge,
    since_sync: f32,
    /// The synced delay's beat, in samples, from its sync input.
    sync_beat: f32,
}

impl Modular {
    fn new(settings: &Settings) -> Self {
        Self {
            routing: Routing::new(settings.panel.cables),
            volts: Volts::ZERO,
            arp: Arp::new(),
            arp_running: false,
            kb_key: 60.0,
            kb_velocity: 0.0,
            aftertouch: 0.0,
            expression: 0.0,
            lfo_phase: 0.0,
            lfo_sync: Edge::default(),
            held: [0.0; 2],
            staircase: 0.0,
            util_phase: 0.0,
            hpf: OnePole::new(),
            fm_coupling: [OnePole::new(); 4],
            env_edges: [[Edge::default(); 2]; 2],
            delay_sync: Edge::default(),
            since_sync: 0.0,
            sync_beat: 0.0,
        }
    }

    /// The voltage at an input: its cable's, or 0 V.
    #[inline(always)]
    fn cv(&self, input: JackIn) -> f32 {
        self.volts.get(self.routing.source(input))
    }

    #[inline(always)]
    fn cv_or(&self, input: JackIn, normal: f32) -> f32 {
        if self.routing.patched(input) {
            self.cv(input)
        } else {
            normal
        }
    }

    /// An audio input at the engine's level.
    #[inline(always)]
    fn audio(&self, input: JackIn, normal: f32) -> f32 {
        if self.routing.patched(input) {
            self.cv(input) / AUDIO_V
        } else {
            normal
        }
    }

    /// Whether the keyboard's gate no longer reaches the filter (0) or amp (1) envelope.
    fn own_gate(&self, env: usize) -> bool {
        let [gate, trigger] = ENV_INPUTS[env];
        self.routing.patched(gate) || self.routing.patched(trigger)
    }

    /// The attenuators and mults, in volts.
    fn utilities(&mut self, knobs: [f32; 3]) {
        // Each attenuator is normalled to 8 V.
        let out = |m: &Self, input, cv, knob| attenuate(m.cv_or(input, ENV_V), knob, m.cv(cv));
        let first = out(self, JackIn::Atten1In, JackIn::Atten1Cv, knobs[0]);
        self.volts.set(JackOut::Atten1, first);
        // With no cable in its output, attenuator 1 adds to attenuator 2's.
        let sum = if self.routing.uses(JackOut::Atten1) { 0.0 } else { first };
        self.volts.set(JackOut::Atten2, sum + out(self, JackIn::Atten2In, JackIn::Atten2Cv, knobs[1]));
        self.volts.set(JackOut::Atten3, out(self, JackIn::Atten3In, JackIn::Atten3Cv, knobs[2]));
        for (mult, inputs) in
            [(JackOut::Mult1, [JackIn::Mult1A, JackIn::Mult1B, JackIn::Mult1C]), (JackOut::Mult2, [JackIn::Mult2A, JackIn::Mult2B, JackIn::Mult2C])]
        {
            if self.routing.uses(mult) {
                // Outputs wired together settle at their mean.
                let (mut sum, mut n) = (0.0, 0.0f32);
                for input in inputs {
                    if self.routing.patched(input) {
                        sum += self.cv(input);
                        n += 1.0;
                    }
                }
                self.volts.set(mult, sum / n.max(1.0));
            }
        }
    }
}

const ENV_INPUTS: [[JackIn; 2]; 2] = [[JackIn::FilterGate, JackIn::FilterTrig], [JackIn::AmpGate, JackIn::AmpTrig]];
const PITCH_INPUTS: [JackIn; 4] = [JackIn::Osc1Pitch, JackIn::Osc2Pitch, JackIn::Osc3Pitch, JackIn::Osc4Pitch];
const FM_INPUTS: [JackIn; 4] = [JackIn::Osc1Fm, JackIn::Osc2Fm, JackIn::Osc3Fm, JackIn::Osc4Fm];
const PWM_INPUTS: [JackIn; 4] = [JackIn::Osc1Pwm, JackIn::Osc2Pwm, JackIn::Osc3Pwm, JackIn::Osc4Pwm];
const MIX_INPUTS: [JackIn; 4] = [JackIn::MixOsc1, JackIn::MixOsc2, JackIn::MixOsc3, JackIn::MixOsc4];
const OSC_OUTPUTS: [JackOut; 4] = [JackOut::Osc1, JackOut::Osc2, JackOut::Osc3, JackOut::Osc4];

/// What the sounding notes give the block: each oscillator's pitch and level, the VCA's velocity gain and the keyboard CV.
struct Playing {
    oscs: [(f32, f32); 4],
    velocity_gain: f32,
    kb_cv: f32,
}

/// Clamps `v` into `[lo, hi]`, returning `fallback` when `v` is NaN or infinite.
#[inline]
fn finite_clamp(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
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
    /// Notes the voice limit took or the arpeggiator let go, for `on_end` at the next chance.
    shed: [Option<Note>; Engine::MAX_ENDS],
    note_counter: u64,
    last_key: f32,
    last_velocity: f32,
    sustain_pedal: bool,
    pitch_bend: f32,
    mod_wheel: f32,

    // 4 Analog VCOs + Glide + Thermal Drift + Noise
    oscs: [Oscillator; 4],
    osc_pitch: [f32; 4],
    drift: AnalogDrift,
    noise: NoiseGen,

    // CP3-style asymmetric transistor mixer saturator (1st-order ADAA)
    cp3: Cp3Mixer,

    // Dual 24 dB Nonlinear Transistor Ladder Filters
    filter1: AnalogLadder,
    filter2: AnalogLadder,

    // Dual ADSR Envelopes & Modulation LFO
    filter_env: Adsr,
    amp_env: Adsr,
    lfo: Lfo,

    // Stereo Analog BBD Delay
    delay: BbdDelay,

    // Last oscillator/noise outputs for audio-rate patchbay feedback
    last_osc_out: [f32; 4],
    last_noise_out: f32,
    /// The Modulation LFO's last sample.
    last_lfo: f32,
    // Peak tracker for sleep detection & voice loudness reporting
    out_peak: f32,

    modular: Modular,
    seq: Sequencer,
    tap: TapTempo,
}

impl Engine {
    pub const VOICES: usize = MAX_VOICES;
    /// The most notes one call tells `on_end` of.
    pub const MAX_ENDS: usize = 2 * MAX_VOICES + ARP_KEYS;

    pub fn new(sample_rate: f32, settings: Settings) -> Self {
        Self::with_calibration(sample_rate, settings, Calibration::default())
    }

    pub fn with_calibration(sample_rate: f32, settings: Settings, cal: Calibration) -> Self {
        let sr = finite_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        let mut filter1 = AnalogLadder::new(sr);
        let mut filter2 = AnalogLadder::new(sr);
        filter1.set_drive(cal.ladder_drive);
        filter1.set_compensation(cal.ladder_comp);
        filter1.set_saturation(cal.ladder_stage_sat, cal.ladder_fb_sat);
        filter2.set_drive(cal.ladder_drive);
        filter2.set_compensation(cal.ladder_comp);
        filter2.set_saturation(cal.ladder_stage_sat, cal.ladder_fb_sat);

        let mut engine = Self {
            sr,
            settings,
            smoothed: Smoothed::of(&settings, &cal),
            cal,
            patchbay: Patchbay::from_cords(settings.patch_cords),
            voices: [VoiceSlot::default(); MAX_VOICES],
            voice_limit: 0,
            shed: [None; Self::MAX_ENDS],
            note_counter: 0,
            last_key: 60.0,
            last_velocity: 0.8,
            sustain_pedal: false,
            pitch_bend: 0.0,
            mod_wheel: 0.0,
            oscs: [Oscillator::new(sr), Oscillator::new(sr), Oscillator::new(sr), Oscillator::new(sr)],
            osc_pitch: [60.0; 4],
            drift: AnalogDrift::new(sr),
            noise: NoiseGen::new(0x4D41_5452),
            cp3: Cp3Mixer::new(f64::from(sr)),
            filter1,
            filter2,
            filter_env: Adsr::new(sr),
            amp_env: Adsr::new(sr),
            lfo: Lfo::new(sr, 0x4C46_4F31),
            delay: BbdDelay::new(sr, &cal),
            last_osc_out: [0.0; 4],
            last_noise_out: 0.0,
            last_lfo: 0.0,
            out_peak: 0.0,
            modular: Modular::new(&settings),
            seq: Sequencer::default(),
            tap: TapTempo::default(),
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
        self.filter1.set_saturation(cal.ladder_stage_sat, cal.ladder_fb_sat);
        self.filter2.set_drive(cal.ladder_drive);
        self.filter2.set_compensation(cal.ladder_comp);
        self.filter2.set_saturation(cal.ladder_stage_sat, cal.ladder_fb_sat);
        self.delay.update_calibration(&cal);
        self.apply_settings();
    }

    /// While it sounds, cutoff, resonance, delay mix and volume glide to their new values; a silent engine takes them at once.
    pub fn set(&mut self, settings: Settings) {
        if self.quiet() {
            self.smoothed = Smoothed::of(&settings, &self.cal);
        }
        let own_gate = [self.modular.own_gate(0), self.modular.own_gate(1)];
        if settings.panel.cables != self.settings.panel.cables {
            self.modular.routing = Routing::new(settings.panel.cables);
        }
        if settings.panel.arp_source == ArpSource::Rec && !self.recording() {
            self.seq.arm();
        }
        self.settings = settings;
        self.patchbay.set_cords(settings.patch_cords);
        self.apply_settings();
        // An envelope given back to the keyboard follows its gate again.
        if !self.any_gated() {
            for (i, env) in [&mut self.filter_env, &mut self.amp_env].into_iter().enumerate() {
                if own_gate[i] && !self.modular.own_gate(i) {
                    env.gate_off();
                }
            }
        }
    }

    pub fn patchbay(&self) -> &Patchbay {
        &self.patchbay
    }

    pub fn patchbay_mut(&mut self) -> &mut Patchbay {
        &mut self.patchbay
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sr = finite_clamp(sample_rate, 8_000.0, 384_000.0, 48_000.0);
        self.tap = TapTempo::default();
        for osc in &mut self.oscs {
            osc.set_sample_rate(self.sr);
        }
        self.drift.set_sample_rate(self.sr);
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
                let high_pass = self.settings.panel.parallel_high_pass && self.settings.filter_routing == FilterRouting::ParallelLpLp;
                self.filter1.set_mode(if high_pass { LadderMode::Hp24 } else { LadderMode::Lp24 });
                self.filter2.set_mode(LadderMode::Lp24);
            }
            FilterRouting::SeriesHpLp => {
                self.filter1.set_mode(LadderMode::Hp24);
                self.filter2.set_mode(LadderMode::Lp24);
            }
        }
        let on = if self.modular.routing.patched(JackIn::ArpPlay) { self.modular.arp_running } else { self.settings.panel.arp_on };
        self.run_arp(on);
        self.drop_kept_keys();
    }

    fn recording(&self) -> bool {
        self.settings.panel.arp_source == ArpSource::Rec
    }

    pub fn sequencer(&self) -> &Sequencer {
        &self.seq
    }

    pub fn set_sequencer(&mut self, seq: Sequencer) {
        self.seq = seq;
    }

    /// The Rest button: enters a rest while recording.
    pub fn record_rest(&mut self) {
        if self.recording() {
            self.seq.rest();
        }
    }

    /// The Tie button: enters a step that holds the last one, while recording.
    pub fn record_tie(&mut self) {
        if self.recording() {
            self.seq.tie();
        }
    }

    /// The Ratchet button: the last step entered plays once more in its time, while recording.
    pub fn record_ratchet(&mut self) {
        if self.recording() {
            self.seq.ratchet();
        }
    }

    /// Empties the sequence, while recording.
    pub fn clear_sequence(&mut self) {
        if self.recording() {
            self.seq.clear();
        }
    }

    /// The Tap button: from the second tap on, the tempo in BPM for [`Panel::arp_bpm`](crate::Panel). An external clock
    /// takes its place.
    pub fn tap_tempo(&mut self) -> Option<f32> {
        if self.modular.routing.patched(JackIn::ArpClock) {
            return None;
        }
        self.tap.tap(self.sr)
    }

    /// Whether it counts the time to another tap, and so needs [`Engine::render`] even while quiet.
    pub fn tapping(&self) -> bool {
        self.tap.waiting()
    }

    /// Recording stops it.
    fn run_arp(&mut self, running: bool) {
        let running = running && !self.recording();
        if self.modular.arp_running && !running {
            self.modular.arp.drop_kept();
            self.end_own_notes();
        }
        self.modular.arp_running = running;
    }

    /// Lets go of the arpeggio's keys that neither Hold, the pedal nor a finger keeps.
    fn drop_kept_keys(&mut self) {
        if !self.settings.panel.arp_hold && !self.sustain_pedal {
            self.modular.arp.drop_kept();
        }
    }

    /// The keyboard's gate at the envelopes it still reaches.
    fn gate_envs(&mut self, on: bool) {
        for (i, env) in [&mut self.filter_env, &mut self.amp_env].into_iter().enumerate() {
            if !self.modular.own_gate(i) {
                if on {
                    env.gate_on();
                } else {
                    env.gate_off();
                }
            }
        }
    }

    /// Ends the arpeggiator's note.
    fn end_own_notes(&mut self) {
        let mut any = false;
        for v in self.voices.iter_mut().filter(|v| v.held && v.note.is_some_and(Note::is_own)) {
            v.held = false;
            v.pending_end = true;
            any = true;
        }
        if any && !self.any_gated() {
            self.gate_envs(false);
        }
    }

    pub fn reset(&mut self) {
        self.voices = [VoiceSlot::default(); MAX_VOICES];
        self.shed = [None; Self::MAX_ENDS];
        self.smoothed = Smoothed::of(&self.settings, &self.cal);
        self.note_counter = 0;
        self.sustain_pedal = false;
        self.pitch_bend = 0.0;
        self.mod_wheel = 0.0;
        for osc in &mut self.oscs {
            osc.reset(0.0);
        }
        self.osc_pitch = [60.0; 4];
        self.drift.reset();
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
        self.last_lfo = 0.0;
        self.out_peak = 0.0;
        self.modular = Modular::new(&self.settings);
        self.seq.release(-1);
        self.tap = TapTempo::default();
        self.run_arp(self.settings.panel.arp_on);
    }

    fn any_gated(&self) -> bool {
        self.voices.iter().any(|v| v.held || v.sustained)
    }

    /// Triggers a note-on, calling `on_end` if an existing note had to be stolen.
    pub fn note_on(&mut self, note: Note, velocity: f32, mut on_end: impl FnMut(Note)) {
        self.report_shed(&mut on_end);
        let velocity = finite_clamp(velocity, 0.0, 1.0, 0.0);
        self.modular.kb_key = f32::from(note.key);
        self.modular.kb_velocity = velocity;
        if self.modular.arp_running {
            let sequence = self.settings.panel.arp_source == ArpSource::Seq;
            self.modular.arp.press(note, velocity, sequence, &mut on_end);
        } else {
            if self.recording() {
                self.seq.press(note.key, velocity, self.settings.paraphony.voice_count());
            }
            self.start(note, velocity, on_end);
        }
    }

    /// Gives a note its voice: the keyboard's, or the arpeggiator's.
    fn start(&mut self, note: Note, vel: f32, on_end: impl FnMut(Note)) {
        let mut on_end = of_host(on_end);
        let was_gated = self.any_gated();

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

        self.place(note, vel, on_end);

        // If no previous note was playing and glide is off, snap oscillator pitches immediately.
        if !was_gated && self.settings.glide_s <= 1e-4 {
            self.osc_pitch = [f32::from(note.key); 4];
        }

        if !was_gated || self.settings.trig_mode == TrigMode::Multi {
            self.gate_envs(true);
        }
    }

    /// The arpeggiator's or sequencer's notes. Tied ones take the place of its last without a new envelope.
    fn start_own(&mut self, hit: &Hit, on_end: &mut impl FnMut(Note)) {
        if hit.tie {
            for v in self.voices.iter_mut().filter(|v| v.note.is_some_and(Note::is_own)) {
                *v = VoiceSlot::default();
            }
        }
        for &key in hit.keys() {
            if hit.tie {
                self.place(Note::own(key), hit.velocity, of_host(&mut *on_end));
            } else {
                self.start(Note::own(key), hit.velocity, &mut *on_end);
            }
        }
    }

    fn place(&mut self, note: Note, vel: f32, mut on_end: impl FnMut(Note)) {
        let cap = self.effective_voice_count();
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
    }

    pub fn note_off(&mut self, filter: Note, _velocity: f32) {
        self.seq.release(filter.key);
        self.release_arp(filter, self.settings.panel.arp_hold || self.sustain_pedal);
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
            self.gate_envs(false);
        }
    }

    fn release_arp(&mut self, filter: Note, keep: bool) {
        let shed = &mut self.shed;
        self.modular.arp.release(filter, keep, &mut |n| {
            if let Some(slot) = shed.iter_mut().find(|s| s.is_none()) {
                *slot = Some(n);
            }
        });
    }

    pub fn choke(&mut self, filter: Note) {
        if filter.key < 0 {
            self.sustain_pedal = false;
        }
        self.seq.release(filter.key);
        if !self.modular.arp.is_empty() {
            self.release_arp(filter, false);
            self.modular.arp.drop_kept();
            if self.modular.arp.is_empty() {
                self.end_own_notes();
            }
        }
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
                self.gate_envs(false);
            }
        }
        self.sustain_pedal = down;
        self.drop_kept_keys();
    }

    pub fn pitch_bend(&mut self, bend: f32) {
        self.pitch_bend = finite_clamp(bend, -1.0, 1.0, 0.0);
    }

    pub fn mod_wheel(&mut self, value: f32) {
        self.mod_wheel = finite_clamp(value, 0.0, 1.0, 0.0);
    }

    /// Key pressure (`0.0..=1.0`), for the KB AT jack.
    pub fn aftertouch(&mut self, value: f32) {
        self.modular.aftertouch = finite_clamp(value, 0.0, 1.0, 0.0);
    }

    /// The expression pedal (`0.0..=1.0`), for the Exp Pedal jack.
    pub fn expression(&mut self, value: f32) {
        self.modular.expression = finite_clamp(value, 0.0, 1.0, 0.0);
    }

    pub fn set_note_tuning(&mut self, filter: Note, semitones: f32) {
        let semitones = finite_clamp(semitones, -120.0, 120.0, 0.0);
        for v in &mut self.voices {
            if v.note.is_some_and(|n| n.matches(filter)) {
                v.tuning = semitones;
            }
        }
    }

    pub fn set_note_volume(&mut self, filter: Note, gain: f32) {
        let gain = finite_clamp(gain, 0.0, 4.0, 1.0);
        for v in &mut self.voices {
            if v.note.is_some_and(|n| n.matches(filter)) {
                v.volume = gain;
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
        self.voices.iter().filter_map(move |v| v.note.filter(|n| !n.is_own()).map(|n| (n, loudness)))
    }

    /// How bright the rate lights of the Modulation LFO and the Utilities LFO are now, `0.0..=1.0`: the LFO's wave, the
    /// Utilities' triangle.
    pub fn lfo_lights(&self) -> [f32; 2] {
        [(0.5 + 0.5 * self.last_lfo).clamp(0.0, 1.0), 2.0 * (self.modular.util_phase - 0.5).abs()]
    }

    /// Whether the synth (envelopes + BBD delay tail) is silent and can sleep.
    pub fn quiet(&self) -> bool {
        !self.any_gated()
            && !self.amp_env.is_active()
            && !self.patchbay.is_patched(PatchDest::VcaCvIn)
            && !self.sounds_alone()
            && self.delay.tail_level() < 1e-5
            && self.out_peak < 1e-5
    }

    /// Whether the panel can sound with no key: a running arpeggio, a drone, or a cable that opens the way to the output.
    fn sounds_alone(&self) -> bool {
        const INPUTS: [JackIn; 10] = [
            JackIn::FilterGate,
            JackIn::FilterTrig,
            JackIn::AmpGate,
            JackIn::AmpTrig,
            JackIn::Vca1In,
            JackIn::Vca2In,
            JackIn::Delay1In,
            JackIn::Delay2In,
            JackIn::ArpPlay,
            JackIn::ArpClock,
        ];
        let m = &self.modular;
        self.settings.panel.vca_mode == VcaMode::Drone || (m.arp_running && !m.arp.is_empty()) || INPUTS.iter().any(|&j| m.routing.patched(j))
    }

    fn playing(&self) -> Playing {
        Playing {
            oscs: [self.target_osc_pitch(0), self.target_osc_pitch(1), self.target_osc_pitch(2), self.target_osc_pitch(3)],
            velocity_gain: (1.0 - self.settings.velocity_sens) + self.settings.velocity_sens * self.last_velocity,
            kb_cv: (self.last_key - 60.0) / 12.0,
        }
    }

    /// The clock and arpeggiator for one sample. True when the notes changed.
    fn tick_arp(&mut self, on_end: &mut impl FnMut(Note)) -> bool {
        let p = &self.settings.panel;
        let m = &mut self.modular;
        let running = match m.cv(JackIn::ArpPlay) {
            _ if !m.routing.patched(JackIn::ArpPlay) => m.arp_running,
            v if v > CLOCK_V => true,
            v if v < STOP_V => false,
            _ => m.arp_running,
        };
        let bpm = finite_clamp(p.arp_bpm, 1.0, 999.0, 120.0);
        let beat = (bpm / (60.0 * self.sr) * volts_to_ratio(m.cv(JackIn::ArpRate))).max(1e-9);
        let division = ARP_DIVISIONS[usize::from(p.arp_division).min(ARP_DIVISIONS.len() - 1)].1;
        let control = ArpControl {
            running: running && p.arp_source != ArpSource::Rec,
            steps: beat / division,
            swing: p.arp_swing * (1.0 / 50.0),
            gate: p.arp_gate,
            mode: p.arp_mode,
            octaves: usize::from(p.arp_octaves.clamp(1, 4)),
            clock_in: m.routing.patched(JackIn::ArpClock).then(|| m.cv(JackIn::ArpClock) > CLOCK_V),
            reset: m.cv(JackIn::ArpReset) > LFO_SYNC_V,
        };
        let sequence = (p.arp_source == ArpSource::Seq).then(|| {
            let steps = self.seq.sequence.steps();
            &steps[..steps.len().min(usize::from(p.seq_length.max(1)))]
        });
        let tick = m.arp.tick(&control, sequence);
        m.volts.set(JackOut::Clock, if m.arp.clock_high() { 2.0 * GATE_V } else { 0.0 });
        if tick.clock {
            // The staircase takes the triangle as the clock rises.
            let quarter = m.lfo_phase + 0.25;
            let quarter = if quarter >= 1.0 { quarter - 1.0 } else { quarter };
            m.staircase = 1.0 - 4.0 * (quarter - 0.5).abs();
        }
        if m.delay_sync.follow(m.cv(JackIn::DelaySync), CLOCK_V).rose {
            m.sync_beat = m.since_sync;
            m.since_sync = 0.0;
        }
        m.since_sync += 1.0;
        if !m.routing.patched(JackIn::DelaySync) {
            m.sync_beat = if control.clock_in.is_some() { m.arp.period() } else { 1.0 / beat };
        }

        self.run_arp(running);
        if tick.off {
            self.end_own_notes();
            self.modular.volts.set(JackOut::ArpGate, 0.0);
        }
        if let Some(hit) = tick.step {
            self.start_own(&hit, on_end);
            let v = &mut self.modular.volts;
            v.set(JackOut::ArpCv, ((self.last_key - 60.0) / 12.0).clamp(-5.0, 5.0));
            v.set(JackOut::ArpVel, hit.velocity * GATE_V);
            v.set(JackOut::ArpGate, GATE_V);
        }
        tick.off || tick.step.is_some()
    }

    /// The Modulation LFO with its range, inputs, second set of shapes and sampled noise.
    fn tick_lfo(&mut self) -> f32 {
        let s = &self.settings;
        let m = &mut self.modular;
        let range = LFO_RANGES[usize::from(s.panel.lfo_range).min(LFO_RANGES.len() - 1)].1;
        // 0.05 Hz is the rate parameter's own lowest, a little under the hardware's 0.07.
        let rate = (s.lfo_rate_hz * range * volts_to_ratio(m.cv(JackIn::LfoRate))).clamp(0.05, LFO_MAX_HZ);
        let synced = m.lfo_sync.follow(m.cv(JackIn::LfoSync), LFO_SYNC_V).rose;
        if synced {
            self.lfo.reset(0.0);
            m.lfo_phase = 0.0;
        }
        let y = self.lfo.tick(rate);
        m.lfo_phase += rate / self.sr;
        let wrapped = m.lfo_phase >= 1.0;
        if wrapped {
            m.lfo_phase -= 1.0;
        }
        if wrapped || synced {
            m.held = [self.last_noise_out, m.held[0]];
        }
        let y = match s.lfo_shape {
            LfoShape::Triangle if s.panel.lfo_second_set => m.staircase,
            LfoShape::Saw if s.panel.lfo_second_set => -y,
            LfoShape::SampleAndHold if s.panel.lfo_second_set => {
                let x = m.lfo_phase;
                m.held[1] + (m.held[0] - m.held[1]) * x * x * (3.0 - 2.0 * x)
            }
            _ => y,
        };
        m.volts.set(JackOut::LfoWave, y * AUDIO_V);
        m.volts.set(JackOut::LfoSampleHold, m.held[0] * NOISE_V);
        y
    }

    fn advance_util_lfo(&mut self, knob_hz: f32, frames: usize) {
        let m = &mut self.modular;
        let rate = (knob_hz * volts_to_ratio(m.cv(JackIn::UtilRate))).clamp(UTIL_LFO_SWEEP.low, UTIL_LFO_MAX_HZ);
        m.util_phase += rate / self.sr * frames as f32;
        if m.util_phase >= 1.0 {
            m.util_phase -= (m.util_phase as u32) as f32;
        }
    }

    /// The Utilities LFO: triangle and square.
    fn tick_util_lfo(&mut self, knob_hz: f32) {
        self.advance_util_lfo(knob_hz, 1);
        let m = &mut self.modular;
        m.volts.set(JackOut::UtilTriangle, (4.0 * (m.util_phase - 0.5).abs() - 1.0) * AUDIO_V);
        m.volts.set(JackOut::UtilSquare, if m.util_phase < 0.5 { AUDIO_V } else { -AUDIO_V });
    }

    /// The envelopes' gate and trigger inputs. A trigger shorter than the attack still plays the whole of it, so an
    /// envelope's End output patched to its trigger loops, as the manual describes.
    fn tick_env_inputs(&mut self) {
        let m = &mut self.modular;
        for (i, env) in [&mut self.filter_env, &mut self.amp_env].into_iter().enumerate() {
            if !m.own_gate(i) {
                continue;
            }
            let [gate_in, trigger_in] = ENV_INPUTS[i];
            let was = m.env_edges[i][0].high;
            let gate = m.env_edges[i][0].follow(m.volts.get(m.routing.source(gate_in)), TRIGGER_V);
            let trigger = m.env_edges[i][1].follow(m.volts.get(m.routing.source(trigger_in)), TRIGGER_V);
            if gate.rose || trigger.rose {
                env.gate_on();
            } else if !gate.high && !trigger.high && (was || matches!(env.stage(), EnvStage::Decay | EnvStage::Sustain)) {
                env.gate_off();
            }
        }
    }

    /// The envelopes', keyboard's and utilities' outputs, from this sample's envelopes.
    fn tick_sources(&mut self, filter_env: f32, amp_env: f32, hpf_k: f32, knobs: [f32; 3]) {
        let end = [self.filter_env.is_active(), self.amp_env.is_active()];
        let m = &mut self.modular;
        for (out, volts) in [
            (JackOut::FilterEnv, filter_env * ENV_V),
            (JackOut::FilterEnvInv, -filter_env * ENV_V),
            (JackOut::FilterEnvEnd, if end[0] { 0.0 } else { GATE_V }),
            (JackOut::AmpEnv, amp_env * ENV_V),
            (JackOut::AmpEnvInv, -amp_env * ENV_V),
            (JackOut::AmpEnvEnd, if end[1] { 0.0 } else { ENV_V }),
        ] {
            m.volts.set(out, volts);
        }
        if m.routing.uses(JackOut::Hpf) {
            let x = m.cv_or(JackIn::HpfIn, m.volts.get(JackOut::Noise));
            let y = m.hpf.tick_hp(x, hpf_k);
            m.volts.set(JackOut::Hpf, y);
        }
        m.utilities(knobs);
    }

    /// The keyboard's and wheels' outputs, which change between runs only.
    fn set_controller_outputs(&mut self) {
        let down = self.modular.arp.any_down() || self.voices.iter().any(|v| v.held && v.note.is_some_and(|n| !n.is_own()));
        let m = &mut self.modular;
        for (out, volts) in [
            (JackOut::KbCv, ((m.kb_key - 60.0) / 12.0).clamp(-5.0, 5.0)),
            (JackOut::KbGate, if down { GATE_V } else { 0.0 }),
            (JackOut::KbVel, m.kb_velocity * GATE_V),
            (JackOut::KbAftertouch, m.aftertouch * GATE_V),
            (JackOut::PitchWheel, self.pitch_bend * GATE_V),
            (JackOut::ModWheel, self.mod_wheel * GATE_V),
            (JackOut::ExpPedal, m.expression * ENV_V),
        ] {
            m.volts.set(out, volts);
        }
    }

    /// The delay time (ms) its knob and the clock give.
    fn synced_delay_ms(&self) -> f32 {
        let cal = &self.cal;
        let knob = ((self.settings.delay_time_ms - cal.bbd_min_ms) / (cal.bbd_max_ms - cal.bbd_min_ms)).clamp(0.0, 1.0);
        let beats = DELAY_DIVISIONS[(knob * (DELAY_DIVISIONS.len() - 1) as f32 + 0.5) as usize];
        let mut ms = beats * self.modular.sync_beat * 1_000.0 / self.sr;
        if !ms.is_finite() || ms <= 0.0 || !cal.bbd_max_ms.is_finite() || cal.bbd_max_ms <= 0.0 {
            return self.settings.delay_time_ms;
        }
        // An echo later than the line holds lands on the beat before it.
        while ms > cal.bbd_max_ms {
            ms *= 0.5;
        }
        ms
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
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32], on_end: impl FnMut(Note)) {
        let mut on_end = of_host(on_end);
        self.tap.advance(left.len().min(right.len()), self.sr);
        self.report_shed(&mut on_end);
        // With the later controls at their defaults the loop has none of their code.
        if self.settings.panel == Panel::default() && self.modular.arp.is_empty() {
            self.run::<false>(left, right, &mut on_end);
        } else {
            self.set_controller_outputs();
            self.run::<true>(left, right, &mut on_end);
        }
    }

    fn run<const PANEL: bool>(&mut self, left: &mut [f32], right: &mut [f32], on_end: &mut impl FnMut(Note)) {
        let frames = left.len().min(right.len());
        let glide_k = if self.settings.glide_s > 1e-4 {
            // Smooth exponential portamento time constant.
            one_pole(1.0 / (self.settings.glide_s * 0.45) as f64, f64::from(self.sr))
        } else {
            1.0
        };
        let target = Smoothed::of(&self.settings, &self.cal);
        let smooth_k = one_pole(SMOOTH_HZ, f64::from(self.sr));
        let panel = self.settings.panel;
        let mut bend_st = self.pitch_bend * self.settings.pitch_bend_range;
        if PANEL {
            bend_st += panel.fine_tune;
        }
        let util_hz = UTIL_LFO_SWEEP.hz(panel.util_lfo_rate);
        let hpf_k = one_pole(f64::from(HPF_SWEEP.hz(panel.hpf_cutoff)), f64::from(self.sr));
        let fm_k = one_pole(FM_COUPLING_HZ, f64::from(self.sr));
        let util_used = self.modular.routing.uses(JackOut::UtilTriangle) || self.modular.routing.uses(JackOut::UtilSquare);
        // The wheel adds vibrato, or scales every amount.
        let (s, wheel) = (&self.settings, self.mod_wheel);
        let [lfo_pitch, lfo_cutoff, lfo_pw] = if PANEL && panel.wheel_scales_lfo {
            [s.lfo_pitch_mod * wheel, s.lfo_cutoff_mod * wheel, s.lfo_pw_mod * wheel]
        } else {
            [s.lfo_pitch_mod + wheel * 0.5, s.lfo_cutoff_mod, s.lfo_pw_mod]
        };

        let mut level_sum = 0.0f32;
        for o in &self.settings.osc {
            level_sum += o.level;
        }
        level_sum += self.settings.noise_level;
        let cp3_drive = self.cal.cp3_base_drive + self.settings.cp3_drive * self.cal.cp3_drive_scale + (level_sum - 1.0).max(0.0) * 1.2;
        let cp3_params = self.cal.cp3_params();
        let thermal_st = self.cal.osc_thermal_drift_cents * 0.01;
        let [cut_tol1, cut_tol2] = self.cal.filter_cutoff_tol;
        let [res_tol1, res_tol2] = self.cal.filter_res_tol;
        let mut playing = self.playing();

        let mut block_peak = 0.0f32;

        for i in 0..frames {
            self.smoothed.follow(&target, smooth_k);
            let Smoothed { cutoff_hz, res1, res2, delay_mix, gain } = self.smoothed;
            let thermal = self.drift.tick();
            if PANEL && self.tick_arp(on_end) {
                playing = self.playing();
            }
            let Playing { oscs: osc_targets, velocity_gain: vel_gain, kb_cv } = playing;
            let lfo_val = if PANEL { self.tick_lfo() } else { self.lfo.tick(self.settings.lfo_rate_hz) };
            self.last_lfo = lfo_val;
            if PANEL {
                if util_used {
                    self.tick_util_lfo(util_hz);
                }
                self.tick_env_inputs();
            }
            let f_env = self.filter_env.tick();
            let a_env = self.amp_env.tick();
            if PANEL {
                self.tick_sources(f_env, a_env, hpf_k, panel.attenuators);
            }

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
            let norm_pitch = lfo_val * lfo_pitch;
            let pitch_all_cv = self.patchbay.eval(PatchDest::PitchAllIn, &signals, norm_pitch);
            let osc2_pitch_cv = self.patchbay.eval(PatchDest::Osc2PitchIn, &signals, 0.0);

            let norm_pw = lfo_val * lfo_pw;
            let pw_cv = self.patchbay.eval(PatchDest::PwIn, &signals, norm_pw);

            // --- 4 Oscillators + Noise ---
            let mut osc_freqs = [0.0f32; 4];
            let mut osc_outs = [0.0f32; 4];
            let mut mix = 0.0f32;
            // Each pitch input is normalled to the one before it.
            let mut pitch_volts = 0.0f32;

            for o in 0..4 {
                let (target_key, note_vol) = osc_targets[o];
                self.osc_pitch[o] += glide_k * (target_key - self.osc_pitch[o]);

                let cfg = self.settings.osc[o];
                let tune_st = if o == 0 { 0.0 } else { cfg.tune_semitones };
                let extra_pitch = if o == 1 { osc2_pitch_cv * 12.0 } else { 0.0 };
                let mut lfo_pitch_cv = pitch_all_cv;
                let mut pw_sum = pw_cv;
                let mut width = 0.5;
                if PANEL {
                    pitch_volts = self.modular.cv_or(PITCH_INPUTS[o], pitch_volts);
                    let assigned = match panel.lfo_pitch_assign {
                        PitchAssign::All => true,
                        PitchAssign::Osc13 => o % 2 == 0,
                        PitchAssign::Osc24 => o % 2 == 1,
                    };
                    if !assigned && !self.patchbay.is_patched(PatchDest::PitchAllIn) {
                        lfo_pitch_cv = 0.0;
                    }
                    pw_sum += self.modular.cv(PWM_INPUTS[o]) / AUDIO_V;
                    if panel.narrow[o] {
                        width = NARROW_WIDTH;
                    }
                }
                let pw = (width + pw_sum * 0.42).clamp(0.05, 0.95);
                let use_pulse = (pw - 0.5).abs() > 1e-3;
                let mut midi = self.osc_pitch[o]
                    + cfg.octave.semitones()
                    + tune_st
                    + bend_st
                    + lfo_pitch_cv * 2.0
                    + extra_pitch
                    + self.cal.osc_drift_cents[o] * 0.01
                    + thermal[o] * thermal_st;
                if PANEL {
                    midi += pitch_volts * 12.0;
                }
                let mut freq = midi_to_hz(midi).clamp(8.0, 0.45 * self.sr);
                if PANEL && self.modular.routing.patched(FM_INPUTS[o]) {
                    // Linear: 5 V swings the frequency by itself. The depth is an estimate.
                    let x = self.modular.cv(FM_INPUTS[o]) / AUDIO_V;
                    freq = (freq * (1.0 + self.modular.fm_coupling[o].tick_hp(x, fm_k))).clamp(8.0, 0.45 * self.sr);
                }
                osc_freqs[o] = freq;

                let (va_wave, invert) = match cfg.waveform {
                    OscWaveform::Triangle => (OscWave::Triangle, false),
                    OscWaveform::Saw => (OscWave::Saw, false),
                    OscWaveform::RevSaw => (OscWave::Saw, true),
                    OscWaveform::Square => (if use_pulse { OscWave::Pulse } else { OscWave::Square }, false),
                };
                self.oscs[o].set_wave(va_wave);

                let raw = if o > 0 && cfg.hard_sync && (!PANEL || panel.sync_enable) {
                    let master_f = osc_freqs[o - 1].max(8.0);
                    let ratio = (freq / master_f).max(1.0);
                    self.oscs[o].tick_sync(master_f, ratio, pw)
                } else {
                    self.oscs[o].tick(freq, pw, 0.0)
                };
                let y = if invert { -raw } else { raw };
                osc_outs[o] = y;
                let input = if PANEL {
                    self.modular.volts.set(OSC_OUTPUTS[o], y * AUDIO_V);
                    self.modular.audio(MIX_INPUTS[o], y)
                } else {
                    y
                };
                mix += input * cfg.level * note_vol * self.cal.osc_output_scale;
            }

            let noise_y = self.noise.tick_white();
            let noise_input = if PANEL {
                self.modular.volts.set(JackOut::Noise, noise_y * NOISE_V);
                self.modular.audio(JackIn::MixNoise, noise_y)
            } else {
                noise_y
            };
            mix += noise_input * self.settings.noise_level * self.cal.noise_output_scale;

            self.last_osc_out = osc_outs;
            self.last_noise_out = noise_y;

            // --- CP3-style Asymmetric Transistor Mixer Saturation ---
            let cp3_out = self.cp3.tick(mix, cp3_drive, cp3_params) * self.cal.cp3_headroom;

            // --- Dual 24 dB Nonlinear Ladder Filters (with subtle analog component tolerance) ---
            let mut env_amount = self.settings.filter_env_amount;
            // The cutoff inputs add 1 V/octave to the knobs; the second is normalled to the first.
            let mut cutoff_volts = [0.0f32; 2];
            if PANEL {
                let m = &mut self.modular;
                m.volts.set(JackOut::Mix, cp3_out * AUDIO_V);
                env_amount = (env_amount + m.cv(JackIn::EnvAmount) / AUDIO_V).clamp(-1.0, 1.0);
                let first = m.cv(JackIn::Cutoff1);
                cutoff_volts = [first, m.cv_or(JackIn::Cutoff2, first) + m.cv(JackIn::Spacing)];
            }
            let norm_cut = f_env * env_amount + lfo_val * lfo_cutoff * 0.5;
            let cut1_cv = self.patchbay.eval(PatchDest::Cutoff1In, &signals, norm_cut);
            let cut2_cv = self.patchbay.eval(PatchDest::Cutoff2In, &signals, norm_cut);

            let kb_oct = kb_cv * self.settings.kb_track;
            let cutoff_hi = self.cal.cutoff_max_hz.min(0.45 * self.sr);
            let f1_hz =
                (cutoff_hz * cut_tol1 * (kb_oct + cut1_cv * self.cal.cutoff_cv_octaves + cutoff_volts[0]).exp2_()).clamp(self.cal.cutoff_min_hz, cutoff_hi);
            let f2_hz = (cutoff_hz
                * cut_tol2
                * (kb_oct + self.settings.filter_spacing_st * (1.0 / 12.0) + cut2_cv * self.cal.cutoff_cv_octaves + cutoff_volts[1]).exp2_())
            .clamp(self.cal.cutoff_min_hz, cutoff_hi);

            let in1 = if PANEL { self.modular.audio(JackIn::Vcf1In, cp3_out) } else { cp3_out };
            let y1 = self.filter1.tick(in1, f1_hz, res1 * res_tol1);
            let normal2 = if self.settings.filter_routing == FilterRouting::SeriesHpLp { y1 } else { cp3_out };
            let in2 = if PANEL { self.modular.audio(JackIn::Vcf2In, normal2) } else { normal2 };
            let y2 = self.filter2.tick(in2, f2_hz, res2 * res_tol2);
            let (mut filt_l, mut filt_r) = match self.settings.filter_routing {
                FilterRouting::StereoLpLp => (y1, y2),
                FilterRouting::SeriesHpLp => (y2, y2),
                FilterRouting::ParallelLpLp if PANEL && panel.parallel_high_pass => (y1 + y2, y1 + y2),
                FilterRouting::ParallelLpLp => (0.65 * y1 + 0.35 * y2, 0.35 * y1 + 0.65 * y2),
            };

            // --- Stereo VCA ---
            let norm_vca = a_env * vel_gain;
            let vca_cv = self.patchbay.eval(PatchDest::VcaCvIn, &signals, norm_vca).clamp(0.0, 2.0);
            let mut vca_gain = [vca_cv; 2];
            if PANEL {
                let m = &mut self.modular;
                m.volts.set(JackOut::Vcf1, y1 * AUDIO_V);
                m.volts.set(JackOut::Vcf2, y2 * AUDIO_V);
                filt_l = m.audio(JackIn::Vca1In, filt_l);
                filt_r = m.audio(JackIn::Vca2In, filt_r);
                // Each VCA input is normalled to 8 V, all of the envelope's level, or of the drone's.
                let level = [JackIn::Vca1Cv, JackIn::Vca2Cv].map(|j| (m.cv_or(j, ENV_V) / ENV_V).clamp(-1.0, 1.0));
                if !self.patchbay.is_patched(PatchDest::VcaCvIn) {
                    vca_gain = match panel.vca_mode {
                        VcaMode::AmpEnv => [vca_cv; 2],
                        VcaMode::Split => [f_env * vel_gain, vca_cv],
                        VcaMode::Drone => [1.0; 2],
                    };
                }
                for (gain, level) in vca_gain.iter_mut().zip(level) {
                    *gain *= if panel.vca_mode == VcaMode::Drone { level.max(0.0) } else { level };
                }
            }
            let vca_l = filt_l * vca_gain[0];
            let vca_r = filt_r * vca_gain[1];

            // --- Stereo Analog BBD Delay ---
            let dt_cv = self.patchbay.eval(PatchDest::DelayTimeIn, &signals, 0.0);
            let fb_cv = self.patchbay.eval(PatchDest::DelayFeedbackIn, &signals, 0.0);
            let (del_l, del_r) = if PANEL {
                self.tick_delay([vca_l, vca_r], dt_cv, fb_cv, delay_mix)
            } else {
                let delay_time = self.settings.delay_time_ms * (dt_cv.clamp(-1.0, 1.0) * 1.5).exp2_();
                let delay_fb = (self.settings.delay_feedback + fb_cv * 0.5).clamp(0.0, 0.98);
                self.delay.tick(vca_l, vca_r, delay_time, self.settings.delay_spacing, delay_fb, delay_mix, self.settings.delay_ping_pong, &self.cal)
            };

            let out_l = del_l * gain;
            let out_r = del_r * gain;
            let out_l = if out_l.is_finite() { out_l } else { 0.0 };
            let out_r = if out_r.is_finite() { out_r } else { 0.0 };
            if PANEL {
                self.modular.volts.set(JackOut::MainLeft, del_l * AUDIO_V);
                self.modular.volts.set(JackOut::MainRight, del_r * AUDIO_V);
            }
            left[i] = out_l;
            right[i] = out_r;
            block_peak = block_peak.max(out_l.abs().max(out_r.abs()));
        }

        if frames > 0 {
            self.out_peak = block_peak;
        }
        if !(PANEL && util_used) {
            // It runs on for its light, a block at a time.
            self.advance_util_lfo(util_hz, frames);
        }

        if self.modular.own_gate(1) || self.settings.panel.vca_mode == VcaMode::Drone {
            // The amp envelope no longer says when a note is over: the host's notes end as they are let go, and the
            // oscillators keep their pitches.
            for v in self.voices.iter_mut().filter(|v| v.pending_end) {
                v.pending_end = false;
                if let Some(n) = &mut v.note {
                    let own = Note::own(n.key);
                    on_end(core::mem::replace(n, own));
                }
            }
        } else if !self.amp_env.is_active() {
            // Emit note_end for released notes once the Amp EG finishes (or immediately if no note is held and amp is idle).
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

    /// The delay with its inputs, sync and outputs. The dry side of the mix is the VCAs, whatever feeds the lines.
    fn tick_delay(&mut self, vca: [f32; 2], time_cv: f32, feedback_cv: f32, mix: f32) -> (f32, f32) {
        let base = if self.settings.panel.delay_sync { self.synced_delay_ms() } else { self.settings.delay_time_ms };
        let s = &self.settings;
        let m = &mut self.modular;
        m.volts.set(JackOut::Vca1, vca[0] * AUDIO_V);
        m.volts.set(JackOut::Vca2, vca[1] * AUDIO_V);
        m.volts.set(JackOut::VcaSum, 0.5 * (vca[0] + vca[1]) * AUDIO_V);

        let both = m.cv(JackIn::DelayTime);
        let spacing = s.delay_spacing.clamp(-0.5, 0.5);
        let time = |input, side: f32| {
            let cv = time_cv + m.cv_or(input, both) / AUDIO_V;
            (base * (cv.clamp(-1.0, 1.0) * 1.5).exp2_()).clamp(self.cal.bbd_min_ms, self.cal.bbd_max_ms) * (1.0 + side * spacing)
        };
        let times = [time(JackIn::DelayTime1, -1.0), time(JackIn::DelayTime2, 1.0)];
        let first = m.cv(JackIn::DelayFeedback);
        let feedback = [first, m.cv_or(JackIn::DelayFeedback2, first)].map(|v| (s.delay_feedback + (feedback_cv + v / AUDIO_V) * 0.5).clamp(0.0, 0.98));
        let ping_pong = if m.routing.patched(JackIn::DelayPingPong) { m.cv(JackIn::DelayPingPong) > TRIGGER_V } else { s.delay_ping_pong };
        let input = [m.audio(JackIn::Delay1In, vca[0]), m.audio(JackIn::Delay2In, vca[1])];

        let (wet_l, wet_r) = self.delay.tick_wet(input, times, feedback, ping_pong, &self.cal);
        m.volts.set(JackOut::Delay1, wet_l * AUDIO_V);
        m.volts.set(JackOut::Delay2, wet_r * AUDIO_V);
        let mix = (mix + m.cv(JackIn::DelayMix) / AUDIO_V).clamp(0.0, 1.0);
        let dry = 1.0 - mix;
        (vca[0] * dry + wet_l * mix, vca[1] * dry + wet_r * mix)
    }
}

/// A rate input's 1 V/octave.
#[inline(always)]
fn volts_to_ratio(volts: f32) -> f32 {
    if volts == 0.0 {
        1.0
    } else {
        volts.exp2_()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::params::ParaphonyMode;
    use crate::patchbay::{PatchCord, PatchSource};
    use crate::seq::Step;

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

    use crate::params::{ArpMode, OscSettings, VcaMode};

    fn cabled(cables: &[(JackOut, JackIn)]) -> Panel {
        let mut panel = Panel::default();
        for &(from, to) in cables {
            panel.cables[to as usize] = from;
        }
        panel
    }

    /// One held note's first `n` samples, dry unless `s` says else.
    fn play(s: Settings, n: usize) -> [std::vec::Vec<f32>; 2] {
        play_with(s, n, |_| {})
    }

    fn play_with(s: Settings, n: usize, start: impl Fn(&mut Engine)) -> [std::vec::Vec<f32>; 2] {
        let mut eng = Engine::new(48_000.0, s);
        start(&mut eng);
        eng.note_on(note(1, 60), 0.8, |_| {});
        render(&mut eng, n)
    }

    fn render(eng: &mut Engine, n: usize) -> [std::vec::Vec<f32>; 2] {
        let mut out = [std::vec![0.0; n], std::vec![0.0; n]];
        let [l, r] = &mut out;
        for (l, r) in l.chunks_mut(128).zip(r.chunks_mut(128)) {
            eng.render(l, r, |_| {});
        }
        assert!(out.iter().flatten().all(|x| x.is_finite()));
        out
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    fn dry() -> Settings {
        Settings { delay_mix: 0.0, filter_spacing_st: 0.0, ..Settings::default() }
    }

    fn solo(osc: usize, waveform: OscWaveform) -> [OscSettings; 4] {
        core::array::from_fn(|i| OscSettings { waveform, level: if i == osc { 0.5 } else { 0.0 }, ..OscSettings::default() })
    }

    /// An output jack's volts for `n` samples with no key.
    fn listen(s: Settings, out: JackOut, n: usize) -> std::vec::Vec<f32> {
        let mut eng = Engine::new(48_000.0, s);
        let (mut l, mut r) = ([0.0f32; 1], [0.0f32; 1]);
        (0..n)
            .map(|_| {
                eng.render(&mut l, &mut r, |_| {});
                eng.modular.volts.get(out)
            })
            .collect()
    }

    /// Cycles in it, from where it crosses zero upwards.
    fn hz(x: &[f32]) -> f32 {
        let up: std::vec::Vec<_> = (1..x.len()).filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0).collect();
        (up.len() - 1) as f32 * 48_000.0 / (up[up.len() - 1] - up[0]) as f32
    }

    #[test]
    fn the_panel_loop_plays_an_old_sound_bit_for_bit() {
        let base = Settings { delay_mix: 0.4, lfo_pitch_mod: 0.3, lfo_cutoff_mod: 0.4, lfo_pw_mod: 0.5, filter_spacing_st: 7.0, ..Settings::default() };
        let mut synced = base;
        synced.osc = [OscSettings { waveform: OscWaveform::Square, ..base.osc[1] }; 4];
        synced.osc[2].hard_sync = true;
        synced.noise_level = 0.3;
        synced.delay_ping_pong = true;
        let mut corded = base;
        for (i, (from, to)) in [
            (PatchSource::LfoOut, PatchDest::Cutoff1In),
            (PatchSource::KbVel, PatchDest::VcaCvIn),
            (PatchSource::Osc3Out, PatchDest::PitchAllIn),
            (PatchSource::ModWheel, PatchDest::DelayTimeIn),
        ]
        .into_iter()
        .enumerate()
        {
            corded.patch_cords[i] = PatchCord::new(from, to, 0.6);
        }
        for s in [base, synced, corded] {
            for filter_routing in [FilterRouting::StereoLpLp, FilterRouting::SeriesHpLp, FilterRouting::ParallelLpLp] {
                for lfo_shape in [LfoShape::Triangle, LfoShape::Saw, LfoShape::Square, LfoShape::Sine, LfoShape::SampleAndHold] {
                    let old = Settings { filter_routing, lfo_shape, ..s };
                    // The high-pass filter has no cable, so its knob is not heard; it only leaves the default panel.
                    let new = Settings { panel: Panel { hpf_cutoff: 0.5, ..Panel::default() }, ..old };
                    let wheel = |e: &mut Engine| e.mod_wheel(0.5);
                    assert!(play_with(old, 6_000, wheel) == play_with(new, 6_000, wheel), "{filter_routing:?} {lfo_shape:?}");
                }
            }
        }
    }

    #[test]
    fn the_lfo_runs_from_0_07_hz_to_1300_hz() {
        let at = |lfo_rate_hz, lfo_range, cables: &[_]| Settings { lfo_rate_hz, panel: Panel { lfo_range, ..cabled(cables) }, ..dry() };
        // A quarter of a 0.07 Hz cycle: the triangle's rise from 0 to 5 V.
        let slow = listen(at(0.07, 0, &[(JackOut::LfoWave, JackIn::Mult1A)]), JackOut::LfoWave, 175_000);
        let top = slow.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert!((top as f32 / 48_000.0 - 1.0 / (4.0 * 0.07)).abs() < 0.02, "{top}");
        for (rate, range, want) in [(30.0, 0, 30.0), (30.0, 1, 200.0), (30.0, 2, 1_300.0), (3.0, 2, 130.0)] {
            let got = hz(&listen(at(rate, range, &[(JackOut::LfoWave, JackIn::Mult1A)]), JackOut::LfoWave, 48_000));
            assert!((got / want - 1.0).abs() < 0.005, "{got} Hz, {want} wanted");
        }
        // The rate input: 1 V/octave, no faster than the hardware's top.
        for (knob, want) in [(1.0 / 8.0, 60.0), (-1.0 / 8.0, 15.0), (1.0, 1_300.0)] {
            let mut s = at(30.0, 0, &[(JackOut::Atten1, JackIn::LfoRate)]);
            s.panel.attenuators[0] = knob;
            let got = hz(&listen(s, JackOut::LfoWave, 48_000));
            assert!((got / want - 1.0).abs() < 0.01, "{got} Hz, {want} wanted");
        }
    }

    #[test]
    fn the_lfo_at_audio_rate_makes_fm_sidebands() {
        let base = Settings {
            osc: solo(0, OscWaveform::Triangle),
            lfo_rate_hz: 30.0,
            lfo_shape: LfoShape::Sine,
            cutoff_hz: 18_000.0,
            filter_env_amount: 0.0,
            resonance_1: 0.0,
            resonance_2: 0.0,
            ..dry()
        };
        let side = |cables: &[_]| {
            let mut s = base;
            s.panel = Panel { lfo_range: 2, ..cabled(cables) };
            dft_mag(&play(s, 24_000)[0][4_800..], 48_000.0, midi_to_hz(60.0) + 1_300.0)
        };
        let (off, on) = (side(&[]), side(&[(JackOut::LfoWave, JackIn::Osc1Fm)]));
        assert!(on > 0.001 && on > 20.0 * off, "{off} without, {on} with");
    }

    #[test]
    fn the_second_set_of_lfo_shapes() {
        let wave = |lfo_shape, second| {
            let s = Settings { lfo_shape, lfo_rate_hz: 10.0, panel: Panel { lfo_second_set: second, hpf_cutoff: 0.1, ..Panel::default() }, ..dry() };
            listen(s, JackOut::LfoWave, 48_000)
        };
        let (saw, ramp) = (wave(LfoShape::Saw, false), wave(LfoShape::Saw, true));
        assert!(saw.iter().zip(&ramp).all(|(a, b)| *a == -b), "the reverse saw is the saw upside down");
        let steps = |x: &[f32]| x.windows(2).filter(|w| w[0] != w[1]).count();
        // 120 BPM in sixteenths: 8 steps a second, each a sample of the 10 Hz triangle.
        let stairs = wave(LfoShape::Triangle, true);
        assert!((7..=8).contains(&steps(&stairs)), "{}", steps(&stairs));
        let (sh, smooth) = (wave(LfoShape::SampleAndHold, false), wave(LfoShape::SampleAndHold, true));
        let jump = |x: &[f32]| x.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!(jump(&sh) > 1.0 && jump(&smooth) < 0.01, "{} {}", jump(&sh), jump(&smooth));
        assert!(peak(&smooth) > 1.0 && peak(&smooth) <= AUDIO_V);
    }

    #[test]
    fn the_utilities_lfo_runs_from_0_07_hz_to_520_hz() {
        assert!((UTIL_LFO_SWEEP.hz(0.0) - 0.07).abs() < 1e-6 && (UTIL_LFO_SWEEP.hz(1.0) - 520.0).abs() < 0.1);
        let mut s = Settings { panel: cabled(&[(JackOut::UtilTriangle, JackIn::Mult1A), (JackOut::UtilSquare, JackIn::Mult1B)]), ..dry() };
        s.panel.util_lfo_rate = 1.0;
        for out in [JackOut::UtilTriangle, JackOut::UtilSquare] {
            let x = listen(s, out, 48_000);
            assert!((hz(&x) - 520.0).abs() < 2.0 && (peak(&x) - 5.0).abs() < 0.1, "{out:?} {}", hz(&x));
        }
        // Its rate input takes it past the knob, to about 620 Hz.
        s.panel.cables[JackIn::UtilRate as usize] = JackOut::Atten1;
        s.panel.attenuators[0] = 1.0;
        assert!((hz(&listen(s, JackOut::UtilTriangle, 48_000)) - 620.0).abs() < 2.0);
    }

    #[test]
    fn the_rate_lights_follow_their_lfos() {
        let util = |hz| UTIL_LFO_SWEEP.knob(hz);
        let blinks = |s: Settings, light: usize| {
            let mut eng = Engine::new(48_000.0, s);
            let lit: std::vec::Vec<f32> = (0..750)
                .map(|_| {
                    render(&mut eng, 128);
                    eng.lfo_lights()[light]
                })
                .collect();
            assert!(lit.iter().all(|x| (0.0..=1.0).contains(x)) && lit.iter().any(|x| *x > 0.95) && lit.iter().any(|x| *x < 0.05));
            (1..lit.len()).filter(|&i| lit[i - 1] < 0.5 && lit[i] >= 0.5).count()
        };
        // Two seconds, with nothing played and nothing patched to the Utilities, then with its output in use.
        for cables in [&[][..], &[(JackOut::UtilTriangle, JackIn::Atten3In)]] {
            let mut s = Settings { lfo_rate_hz: 4.0, panel: cabled(cables), ..Settings::default() };
            s.panel.util_lfo_rate = util(3.0);
            assert!((7..=9).contains(&blinks(s, 0)) && (5..=7).contains(&blinks(s, 1)), "{cables:?}");
        }
    }

    #[test]
    fn attenuators_and_mults() {
        let last = |knobs, cables: &[_], out| {
            let s = Settings { panel: Panel { attenuators: knobs, ..cabled(cables) }, ..dry() };
            *listen(s, out, 8).last().unwrap()
        };
        // With no input an attenuator is a voltage source, 8 V either way.
        assert_eq!(last([0.0, 0.0, -1.0], &[], JackOut::Atten3), -8.0);
        assert_eq!(last([0.0, 0.0, 0.25], &[], JackOut::Atten3), 2.0);
        // Attenuator 1 adds to 2 until its own output has a cable.
        assert_eq!(last([0.25, 0.5, 0.0], &[], JackOut::Atten2), 6.0);
        assert_eq!(last([0.25, 0.5, 0.0], &[(JackOut::Atten1, JackIn::Mult1A)], JackOut::Atten2), 4.0);
        // -100 % inverts.
        assert_eq!(last([0.5, 0.0, -1.0], &[(JackOut::Atten1, JackIn::Atten3In)], JackOut::Atten3), -4.0);
        // A mult's inputs settle at their mean; a jack with no cable does not count.
        let two = [(JackOut::Atten1, JackIn::Mult1A), (JackOut::Atten3, JackIn::Mult1C), (JackOut::Mult1, JackIn::Mult2A)];
        assert_eq!(last([1.0, 0.0, -0.5], &two, JackOut::Mult1), 2.0);
        assert_eq!(last([1.0, 0.0, -0.5], &two[..1], JackOut::Mult1), 0.0, "a mult nobody listens to is not worked out");
    }

    #[test]
    fn the_high_pass_filter_takes_the_lows_out() {
        let level = |knob| {
            // Osc 1 (262 Hz) through the filter to the mixer's noise input.
            let mut s = Settings { osc: solo(0, OscWaveform::Triangle), noise_level: 0.5, cutoff_hz: 18_000.0, resonance_1: 0.0, ..dry() };
            s.osc[0].level = 0.0;
            s.panel = cabled(&[(JackOut::Osc1, JackIn::HpfIn), (JackOut::Hpf, JackIn::MixNoise)]);
            s.panel.hpf_cutoff = knob;
            peak(&play(s, 9_600)[0][4_800..])
        };
        let (open, cut) = (level(0.0), level(HPF_SWEEP.knob(2_620.0)));
        assert!((cut / open - 0.1).abs() < 0.05, "a decade under the cutoff is 20 dB down: {open} {cut}");
        // With no cable it filters the noise.
        let s = Settings { panel: Panel { hpf_cutoff: 0.2, ..cabled(&[(JackOut::Hpf, JackIn::Mult1A)]) }, ..dry() };
        assert!(peak(&listen(s, JackOut::Hpf, 480)) > 4.0);
    }

    #[test]
    fn a_cable_in_cutoff_2_breaks_its_normal_from_cutoff_1() {
        let plain = play(dry(), 9_600);
        // Subtle per-filter analog tolerance gives natural stereo width in Stereo LP/LP.
        assert!(plain[0] != plain[1], "per-filter analog tolerance should differentiate VCF1 and VCF2");
        let both = play(Settings { panel: cabled(&[(JackOut::LfoWave, JackIn::Cutoff1)]), ..dry() }, 9_600);
        assert!(both[0] != plain[0] && both[1] != plain[1], "cutoff 1's cable reaches both filters");
        for cable in [JackOut::DeadPatch, JackOut::KbAftertouch] {
            let one = play(Settings { panel: cabled(&[(JackOut::LfoWave, JackIn::Cutoff1), (cable, JackIn::Cutoff2)]), ..dry() }, 9_600);
            assert!(one[0] == both[0] && one[1] == plain[1], "{cable:?}: filter 2 no longer follows it");
        }
        // Pressure on Cutoff 2 alone moves filter 2 alone.
        let s = Settings { panel: cabled(&[(JackOut::KbAftertouch, JackIn::Cutoff2)]), ..dry() };
        let pressed = play_with(s, 9_600, |e| e.aftertouch(0.7));
        assert!(pressed[0] == plain[0] && pressed[1] != plain[1]);
    }

    #[test]
    fn pitch_inputs_are_normalled_down_the_row() {
        let sound = |osc, cables: &[_]| play(Settings { osc: solo(osc, OscWaveform::Saw), panel: cabled(cables), ..dry() }, 4_800);
        let patch = (JackOut::FilterEnvInv, JackIn::Osc2Pitch);
        for osc in 0..4 {
            assert_eq!(sound(osc, &[patch]) != sound(osc, &[]), osc >= 1, "osc {}", osc + 1);
            let stopped = sound(osc, &[patch, (JackOut::DeadPatch, JackIn::Osc4Pitch)]);
            assert_eq!(stopped != sound(osc, &[]), osc == 1 || osc == 2, "osc {} with a dead patch in 4", osc + 1);
        }
    }

    #[test]
    fn mixer_filter_and_vca_inputs_replace_what_feeds_them() {
        let silent = |to: &[JackIn]| {
            peak(&play(Settings { panel: cabled(&to.iter().map(|&j| (JackOut::DeadPatch, j)).collect::<std::vec::Vec<_>>()), ..dry() }, 4_800)[0])
        };
        assert!(silent(&[]) > 0.05);
        assert!(silent(&[JackIn::MixOsc1, JackIn::MixOsc2]) < 1e-3);
        assert!(silent(&[JackIn::Vcf1In]) < 1e-3);
        assert_eq!(silent(&[JackIn::Vca1In]), 0.0);
        assert_eq!(silent(&[JackIn::Vca1Cv]), 0.0);
        // In series VCF 2 is normalled to VCF 1.
        let series = |j| peak(&play(Settings { filter_routing: FilterRouting::SeriesHpLp, panel: cabled(&[(JackOut::DeadPatch, j)]), ..dry() }, 4_800)[0]);
        assert!(series(JackIn::Vcf1In) < 1e-3 && series(JackIn::Vcf2In) < 1e-3 && series(JackIn::Osc1Fm) > 0.01);
    }

    #[test]
    fn velocity_at_the_delay_time_input_moves_the_echo() {
        let echo = |velocity: f32, cables: &[_]| {
            let s = Settings { delay_mix: 1.0, delay_feedback: 0.0, delay_spacing: 0.0, delay_time_ms: 100.0, panel: cabled(cables), ..Settings::default() };
            let mut eng = Engine::new(48_000.0, s);
            // The line's time follows its input slowly: let it arrive before the note that sounds.
            eng.note_on(note(1, 60), velocity, |_| {});
            render(&mut eng, 48_000);
            eng.note_off(Note::NONE, 0.0);
            render(&mut eng, 96_000);
            eng.note_on(note(2, 60), velocity, |_| {});
            render(&mut eng, 24_000)[0].iter().position(|x| x.abs() > 0.01).unwrap() as f32 / 48.0
        };
        let patch = [(JackOut::KbVel, JackIn::DelayTime)];
        let (soft, hard, normal) = (echo(0.2, &patch), echo(0.8, &patch), echo(0.8, &[]));
        // 1.5 octaves for 5 V: 100 ms by 2^(1.5 * velocity).
        for (got, want) in [(soft, 100.0 * 0.3f32.exp2_()), (hard, 100.0 * 1.2f32.exp2_()), (normal, 100.0)] {
            assert!((got - want).abs() < 6.0, "{got} ms, {want} wanted");
        }
    }

    #[test]
    fn vca_modes() {
        let slow_amp = Settings { amp_attack_s: 5.0, filter_attack_s: 0.001, filter_env_amount: 0.0, ..dry() };
        let mode = |vca_mode| {
            let mut s = slow_amp;
            s.panel.vca_mode = vca_mode;
            play(s, 2_400)
        };
        let (amp, split) = (mode(VcaMode::AmpEnv), mode(VcaMode::Split));
        assert!(peak(&amp[0]) < 0.02 && peak(&split[0]) > 0.05, "in Split the filter envelope opens the left");
        assert!(split[1] == amp[1], "and the amp envelope the right");
        // A drone needs no key, and stops at 0 V.
        let drone = |cables: &[_]| {
            let mut eng = Engine::new(48_000.0, Settings { panel: Panel { vca_mode: VcaMode::Drone, ..cabled(cables) }, ..dry() });
            let x = render(&mut eng, 4_800);
            assert!(!eng.quiet());
            [peak(&x[0]), peak(&x[1])]
        };
        let [l, r] = drone(&[]);
        assert!(l > 0.05 && r > 0.05);
        assert_eq!(drone(&[(JackOut::DeadPatch, JackIn::Vca1Cv)])[0], 0.0);
        // Its chord stays when the keys go, and the host hears of their end.
        let mut eng = Engine::new(48_000.0, Settings { panel: Panel { vca_mode: VcaMode::Drone, ..Panel::default() }, ..dry() });
        eng.note_on(note(1, 60), 0.8, |_| {});
        eng.note_on(note(2, 67), 0.8, |_| {});
        eng.note_off(Note::NONE, 0.0);
        let mut ended = std::vec::Vec::new();
        for _ in 0..2 {
            eng.render(&mut [0.0; 128], &mut [0.0; 128], |n| ended.push(n.id));
        }
        assert_eq!((ended, osc_targets(&eng)), (std::vec![1, 2], [60.0, 60.0, 67.0, 67.0]));
    }

    #[test]
    fn an_envelope_s_end_at_its_trigger_loops_it() {
        let s = Settings {
            amp_attack_s: 0.01,
            amp_release_s: 0.05,
            panel: cabled(&[(JackOut::AmpEnvEnd, JackIn::AmpTrig), (JackOut::DeadPatch, JackIn::FilterGate)]),
            ..dry()
        };
        let mut eng = Engine::new(48_000.0, s);
        let (mut starts, mut top, mut was) = (0, 0.0f32, false);
        for i in 0..48_000 {
            if i == 24_000 {
                // A parameter event in the middle does not stop it.
                eng.set(s);
            }
            eng.render(&mut [0.0], &mut [0.0], |_| {});
            starts += usize::from(eng.amp_env.is_active() && !was);
            was = eng.amp_env.is_active();
            top = top.max(eng.amp_env.level());
        }
        assert!((12..=22).contains(&starts) && top == 1.0, "{starts} starts, up to {top}");
        // Its keyboard gate is broken: a dead patch keeps the filter envelope shut.
        eng.note_on(note(1, 60), 0.8, |_| {});
        render(&mut eng, 480);
        assert!(!eng.filter_env.is_active());
        // The host's note ends when it is let go, though the envelope never rests; without the cable it does rest.
        eng.note_off(note(1, 60), 0.0);
        let mut ended = 0;
        eng.render(&mut [0.0; 16], &mut [0.0; 16], |_| ended += 1);
        assert_eq!(ended, 1);
        eng.set(Settings { panel: Panel::default(), ..s });
        render(&mut eng, 192_000);
        assert!(eng.quiet());
    }

    #[test]
    fn a_gate_input_plays_an_envelope() {
        let s = Settings { panel: cabled(&[(JackOut::Clock, JackIn::AmpGate), (JackOut::Clock, JackIn::LfoSync)]), amp_release_s: 0.005, ..dry() };
        let x = listen(s, JackOut::AmpEnv, 48_000);
        let starts = x.windows(2).filter(|w| w[0] == 0.0 && w[1] > 0.0).count();
        assert!((7..=8).contains(&starts), "8 sixteenths in a second at 120 BPM: {starts}");
    }

    fn sequencer(arp_source: ArpSource, arp_on: bool) -> Settings {
        Settings { amp_release_s: 0.005, panel: Panel { arp_source, arp_on, ..Panel::default() }, ..dry() }
    }

    #[test]
    fn a_recorded_sequence_plays() {
        let mut eng = Engine::new(48_000.0, sequencer(ArpSource::Rec, true));
        for key in [60, 64, 67, 71] {
            eng.note_on(note(1, key), 1.0, |_| {});
        }
        render(&mut eng, 64);
        assert!(eng.amp_env.is_active() && !eng.modular.arp_running, "the keys sound as they are recorded, and nothing plays");
        eng.note_off(Note::NONE, 0.0);
        eng.record_tie();
        eng.record_rest();
        eng.note_on(note(1, 62), 0.5, |_| {});
        eng.record_ratchet();
        eng.note_off(Note::NONE, 0.0);
        render(&mut eng, 48_000);

        eng.set(sequencer(ArpSource::Seq, true));
        for press in [Engine::record_rest, Engine::record_tie, Engine::record_ratchet, Engine::clear_sequence] {
            press(&mut eng);
        }
        assert_eq!(eng.sequencer().sequence.steps().len(), 4, "out of Rec the buttons do nothing");
        render(&mut eng, 192_000);
        assert!(eng.quiet(), "it waits for a key");
        eng.note_on(note(9, 72), 0.8, |_| {});
        let own = |eng: &Engine| -> std::vec::Vec<i16> { eng.voices.iter().filter(|v| v.held).filter_map(|v| v.note).map(|n| n.key).collect() };
        let volts = |eng: &Engine| [JackOut::ArpCv, JackOut::ArpVel, JackOut::ArpGate, JackOut::KbCv].map(|j| eng.modular.volts.get(j));
        // A sixteenth is 6000 samples; look at 1000 and 5000 into each.
        let mut seen = std::vec::Vec::new();
        for _ in 0..4 {
            render(&mut eng, 1_000);
            seen.push((own(&eng), volts(&eng)));
            render(&mut eng, 4_000);
            seen.push((own(&eng), volts(&eng)));
            render(&mut eng, 1_000);
        }
        let chord = std::vec![72, 76, 79, 83];
        assert_eq!([&seen[0].0, &seen[1].0, &seen[2].0], [&chord; 3], "through the first step and into the tie");
        assert_eq!(seen[0].1, [23.0 / 12.0, 5.0, 5.0, 1.0]);
        for i in [3, 4, 5] {
            assert_eq!((seen[i].0.len(), seen[i].1[2]), (0, 0.0), "the tie's end and the rest");
        }
        assert_eq!((&seen[6].0, seen[6].1[0], seen[6].1[2]), (&std::vec![74], 14.0 / 12.0, 5.0));
        assert!((seen[6].1[1] - 2.5).abs() < 0.02, "{}", seen[6].1[1]);
        eng.note_off(Note::NONE, 0.0);
        render(&mut eng, 192_000);
        assert!(eng.quiet());

        // A shorter length leaves the later steps out; Rec again stops the playing.
        let mut s = sequencer(ArpSource::Seq, true);
        s.panel.seq_length = 1;
        eng.set(s);
        eng.note_on(note(9, 60), 0.8, |_| {});
        render(&mut eng, 6_000 * 3 + 1_000);
        assert_eq!(own(&eng), [60, 64, 67, 71]);
        eng.set(sequencer(ArpSource::Rec, true));
        assert!(own(&eng).is_empty());
        eng.reset();
        assert_eq!(eng.sequencer().sequence.steps().len(), 4, "a reset keeps the sequence");
        eng.clear_sequence();
        assert!(eng.sequencer().sequence.steps().is_empty());
    }

    #[test]
    fn ties_keep_the_envelope_and_ratchets_start_it_again() {
        // How often the amp envelope starts in the step after a first note, in both trigger modes.
        for trig_mode in [TrigMode::Single, TrigMode::Multi] {
            let starts = |second: Step| {
                let mut s = Settings { trig_mode, amp_attack_s: 0.001, amp_decay_s: 0.02, amp_sustain: 0.2, ..sequencer(ArpSource::Seq, true) };
                s.panel.arp_gate = 0.9;
                let mut eng = Engine::new(48_000.0, s);
                let mut sequence = crate::Sequence::new();
                assert!(sequence.push(Step { keys: [60, 0, 0, 0], count: 1, velocity: 100, ..Step::REST }) && sequence.push(second));
                eng.set_sequencer(Sequencer::new(sequence));
                eng.note_on(note(1, 60), 0.8, |_| {});
                render(&mut eng, 5_990);
                let (mut n, mut was) = (0, false);
                for _ in 0..5_900 {
                    render(&mut eng, 1);
                    let attack = eng.amp_env.stage() == EnvStage::Attack;
                    n += usize::from(attack && !was);
                    was = attack;
                }
                (n, eng.osc_pitch)
            };
            let note = Step { keys: [67, 0, 0, 0], count: 1, velocity: 100, ..Step::REST };
            assert_eq!(starts(note), (1, [67.0; 4]));
            assert_eq!(starts(Step::TIE), (0, [60.0; 4]));
            assert_eq!(starts(Step { tie: true, ..note }), (0, [67.0; 4]), "legato");
            assert_eq!(starts(Step { ratchet: 4, ..note }), (4, [67.0; 4]));
        }
    }

    #[test]
    fn taps_give_a_tempo_until_a_clock_is_patched() {
        let mut eng = Engine::new(48_000.0, Settings::default());
        assert_eq!(eng.tap_tempo(), None);
        render(&mut eng, 30_000);
        assert!(eng.quiet() && eng.tapping());
        assert_eq!(eng.tap_tempo(), Some(96.0));
        render(&mut eng, 144_001);
        assert!(!eng.tapping());
        eng.set(Settings { panel: cabled(&[(JackOut::UtilSquare, JackIn::ArpClock)]), ..Settings::default() });
        eng.tap_tempo();
        render(&mut eng, 30_000);
        assert_eq!(eng.tap_tempo(), None);
    }

    #[test]
    fn the_arpeggiator_plays_the_held_keys() {
        let panel = Panel { arp_on: true, arp_octaves: 2, arp_mode: ArpMode::Order, ..Panel::default() };
        let s = Settings { amp_release_s: 0.005, panel, ..dry() };
        let mut eng = Engine::new(48_000.0, s);
        for (id, key) in [(1, 60), (2, 67)] {
            eng.note_on(note(id, key), 0.8, |_| {});
        }
        let mut played = std::vec::Vec::new();
        let mut ended = std::vec::Vec::new();
        let mut run = |eng: &mut Engine, n: usize| {
            played.clear();
            let mut gate = false;
            for _ in 0..n {
                eng.render(&mut [0.0], &mut [0.0], |n| ended.push(n));
                let now = eng.modular.volts.get(JackOut::ArpGate) > 0.0;
                if now && !gate {
                    assert_eq!(eng.modular.volts.get(JackOut::ArpCv), (eng.last_key - 60.0) / 12.0);
                    assert_eq!(eng.osc_pitch, [eng.last_key; 4]);
                    assert!(eng.amp_env.is_active());
                    played.push(eng.last_key);
                }
                gate = now;
            }
            (played.clone(), core::mem::take(&mut ended))
        };
        assert_eq!(run(&mut eng, 30_000), (std::vec![60.0, 67.0, 72.0, 79.0, 60.0], std::vec![]), "a sixteenth is 6000 samples");
        assert_eq!(eng.modular.volts.get(JackOut::KbCv), 7.0 / 12.0, "the keyboard's own CV holds its last key");

        // Hold keeps it going with the keys up; the host's notes are over.
        eng.set(Settings { panel: Panel { arp_hold: true, ..panel }, ..s });
        eng.note_off(Note::NONE, 0.0);
        let (keys, notes) = run(&mut eng, 12_000);
        assert_eq!((keys.len(), notes), (2, std::vec![note(1, 60), note(2, 67)]));
        assert!(!eng.quiet() && eng.active_notes().count() == 0);
        // Without it the pattern stops, and the synth can sleep.
        eng.set(s);
        assert_eq!(run(&mut eng, 192_000), (std::vec![], std::vec![]));
        assert!(eng.quiet());

        // Turned off in the middle of a step, it lets go.
        eng.note_on(note(3, 60), 0.8, |_| {});
        run(&mut eng, 100);
        eng.set(Settings { panel: Panel::default(), ..s });
        eng.note_off(note(3, 60), 0.0);
        run(&mut eng, 192_000);
        assert!(eng.quiet());
    }

    #[test]
    fn the_on_off_input_starts_the_arpeggiator() {
        // The wheel is the switch: over 3.6 V it runs, under 1 V it stops.
        let mut eng = Engine::new(48_000.0, Settings { panel: cabled(&[(JackOut::ModWheel, JackIn::ArpPlay)]), ..dry() });
        eng.mod_wheel(1.0);
        render(&mut eng, 128);
        eng.note_on(note(1, 60), 0.8, |_| {});
        render(&mut eng, 128);
        assert!(eng.modular.volts.get(JackOut::ArpGate) > 0.0);
        eng.mod_wheel(0.0);
        render(&mut eng, 128);
        assert_eq!(eng.modular.volts.get(JackOut::ArpGate), 0.0);
    }

    #[test]
    fn the_synced_delay_follows_the_clock() {
        let ms = |time, bpm, cables: &[_]| {
            let s = Settings { delay_time_ms: time, panel: Panel { delay_sync: true, arp_bpm: bpm, ..cabled(cables) }, ..Settings::default() };
            let mut eng = Engine::new(48_000.0, s);
            render(&mut eng, 48_000);
            eng.synced_delay_ms()
        };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.5, "{a} ms, {b} wanted");
        near(ms(15.0, 120.0, &[]), 62.5);
        near(ms(15.0, 60.0, &[]), 125.0);
        near(ms(680.0, 120.0, &[]), 500.0); // Two beats are longer than the line: the nearest that fits.
                                            // From its own input: a beat is the time between two clocks, a sixteenth here.
        near(ms(15.0, 60.0, &[(JackOut::Clock, JackIn::DelaySync)]), 31.25);
    }

    #[test]
    fn wheel_assign_width_and_fine_tune() {
        let s = Settings { lfo_pitch_mod: 1.0, lfo_rate_hz: 20.0, ..dry() };
        let sound =
            |s: Settings, osc, panel, wheel: f32| play_with(Settings { osc: solo(osc, OscWaveform::Square), panel, ..s }, 4_800, move |e| e.mod_wheel(wheel));
        let still = |osc| sound(dry(), osc, Panel::default(), 0.0);
        let scales = Panel { wheel_scales_lfo: true, ..Panel::default() };
        assert!(sound(s, 0, scales, 0.0) == still(0), "a wheel at rest: no modulation");
        assert!(sound(s, 0, scales, 1.0) == sound(s, 0, Panel::default(), 0.0), "a full one: all of it");
        let even = Panel { lfo_pitch_assign: PitchAssign::Osc24, ..Panel::default() };
        for osc in 0..4 {
            assert_eq!(sound(s, osc, even, 0.0) == still(osc), osc % 2 == 0, "osc {}", osc + 1);
        }
        let narrow = Panel { narrow: [true, false, false, false], ..Panel::default() };
        assert!(sound(dry(), 0, narrow, 0.0) != still(0) && sound(dry(), 1, narrow, 0.0) == still(1));
        let clean = Settings { osc: solo(0, OscWaveform::Triangle), panel: Panel { fine_tune: 1.0, ..Panel::default() }, ..dry() };
        let x = &play(clean, 24_000)[0][4_800..];
        assert!(dft_mag(x, 48_000.0, midi_to_hz(61.0)) > 20.0 * dft_mag(x, 48_000.0, midi_to_hz(60.0)));
    }

    #[test]
    fn parallel_high_pass_is_a_notch_in_mono() {
        let s = Settings { filter_routing: FilterRouting::ParallelLpLp, panel: Panel { parallel_high_pass: true, ..Panel::default() }, ..dry() };
        let x = play(s, 4_800);
        assert!(x[0] == x[1] && peak(&x[0]) > 0.05 && x != play(Settings { panel: Panel::default(), ..s }, 4_800));
    }

    #[test]
    fn any_cables_stay_finite() {
        let mut rng = 1u32;
        let mut next = |n: usize| va_dsp::rng::xorshift(&mut rng) as usize % n;
        for _ in 0..60 {
            let mut s = Settings { resonance_1: 1.0, resonance_2: 1.0, delay_feedback: 0.98, cp3_drive: 1.0, noise_level: 1.0, ..Settings::default() };
            for cable in &mut s.panel.cables {
                if next(2) == 0 {
                    *cable = JackOut::ALL[next(JackOut::COUNT)];
                }
            }
            s.panel.attenuators = [1.0, -1.0, 0.5];
            s.panel.delay_sync = next(2) == 0;
            s.panel.arp_on = next(2) == 0;
            let x = play(s, 4_800);
            assert!(peak(&x[0]).max(peak(&x[1])) < 20.0);
        }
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

    #[test]
    fn synced_delay_with_zero_or_non_finite_bpm_never_hangs_or_produces_nan() {
        for bpm in [0.0, -60.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut s = Settings { delay_mix: 0.5, ..Settings::default() };
            s.panel.delay_sync = true;
            s.panel.arp_on = true;
            s.panel.arp_bpm = bpm;
            let mut eng = Engine::new(48_000.0, s);
            eng.note_on(note(1, 60), 0.8, |_| {});
            let (mut l, mut r) = ([0.0f32; 256], [0.0f32; 256]);
            eng.render(&mut l, &mut r, |_| {});
            assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()), "bpm={bpm}");
            assert!(eng.synced_delay_ms().is_finite(), "bpm={bpm}");
        }
    }

    #[test]
    fn non_finite_inputs_and_rates_stay_finite() {
        for sr in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -48_000.0] {
            let mut eng = Engine::new(sr, Settings::default());
            eng.note_on(note(1, 60), f32::NAN, |_| {});
            eng.pitch_bend(f32::NAN);
            eng.mod_wheel(f32::INFINITY);
            eng.aftertouch(f32::NEG_INFINITY);
            eng.expression(f32::NAN);
            eng.set_note_tuning(note(1, 60), f32::NAN);
            eng.set_note_volume(note(1, 60), f32::INFINITY);
            let (mut l, mut r) = ([0.0f32; 128], [0.0f32; 128]);
            eng.render(&mut l, &mut r, |_| {});
            assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()), "sr={sr}");
        }
    }

    #[test]
    fn sample_rates_self_oscillation_and_block_sizes_stay_bounded() {
        for sr in [8_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 192_000.0, 384_000.0] {
            let s = Settings {
                cutoff_hz: 18_000.0,
                resonance_1: 1.0,
                resonance_2: 1.0,
                cp3_drive: 1.0,
                delay_mix: 0.4,
                delay_feedback: 0.9,
                ..Settings::default()
            };
            let mut eng = Engine::new(sr, s);
            eng.note_on(note(1, 60), 0.9, |_| {});
            for frames in [0usize, 1, 64, 4096] {
                let mut l = std::vec![0.0f32; frames];
                let mut r = std::vec![0.0f32; frames];
                eng.render(&mut l, &mut r, |_| {});
                assert!(l.iter().chain(r.iter()).all(|x| x.is_finite() && x.abs() < 20.0), "sr={sr} frames={frames}");
            }
            // A zero-frame render must not wipe out_peak to zero while sounding.
            let peak_before = eng.out_peak;
            assert!(peak_before > 0.01, "sr={sr} peak_before={peak_before}");
            eng.render(&mut [], &mut [], |_| {});
            assert_eq!(eng.out_peak, peak_before, "sr={sr}: 0-frame render must preserve out_peak");
        }
    }
}
