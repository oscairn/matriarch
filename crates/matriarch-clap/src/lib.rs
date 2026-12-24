// SPDX-License-Identifier: AGPL-3.0-or-later
//! Oscairn Matriarch as a CLAP instrument on the Oscairn plugin SDK: panel parameters,
//! semi-modular patchbay slots, paraphonic notes, pitch bend, mod wheel, sustain pedal,
//! `oscairn.voice-budget`, and deterministic state save/load around `oscairn-matriarch-core`.

use oscairn_matriarch_core::{
    BbdDelay, Calibration, Engine, FilterRouting, LfoShape, OscOctave, OscSettings, OscWaveform, ParaphonyMode, PatchCord, PatchDest, PatchSource, Settings,
    TrigMode, MAX_PATCH_CORDS,
};
use oscairn_plugin::clap_sys::entry::clap_plugin_entry;
use oscairn_plugin::clap_sys::events::{CLAP_NOTE_EXPRESSION_TUNING, CLAP_NOTE_EXPRESSION_VOLUME};
use oscairn_plugin::sys::oscairn_role::{OSCAIRN_ROLE_CUTOFF, OSCAIRN_ROLE_LEVEL, OSCAIRN_ROLE_RESONANCE};
use oscairn_plugin::{
    AudioPort, Block, Class, Descriptor, Event, Factory, Host, Memory, Note, NotePort, Param, Params, Plugin, Status, VoiceContext, VoiceNote, CLAP_VERSION,
};
use std::ffi::{c_char, c_void, CStr};

/// Stable CLAP parameter IDs for Oscairn Matriarch.
pub mod id {
    // Play & Global
    pub const PARAPHONY: u32 = 1;
    pub const TRIG_MODE: u32 = 2;
    pub const GLIDE: u32 = 3;
    pub const VOLUME: u32 = 4;
    pub const PITCH_BEND_RANGE: u32 = 5;
    pub const VELOCITY: u32 = 6;

    // Osc 1
    pub const OSC1_WAVE: u32 = 10;
    pub const OSC1_OCTAVE: u32 = 11;
    pub const OSC1_LEVEL: u32 = 12;

    // Osc 2
    pub const OSC2_WAVE: u32 = 13;
    pub const OSC2_OCTAVE: u32 = 14;
    pub const OSC2_TUNE: u32 = 15;
    pub const OSC2_SYNC: u32 = 16;
    pub const OSC2_LEVEL: u32 = 17;

    // Osc 3
    pub const OSC3_WAVE: u32 = 18;
    pub const OSC3_OCTAVE: u32 = 19;
    pub const OSC3_TUNE: u32 = 20;
    pub const OSC3_SYNC: u32 = 21;
    pub const OSC3_LEVEL: u32 = 22;

    // Osc 4
    pub const OSC4_WAVE: u32 = 23;
    pub const OSC4_OCTAVE: u32 = 24;
    pub const OSC4_TUNE: u32 = 25;
    pub const OSC4_SYNC: u32 = 26;
    pub const OSC4_LEVEL: u32 = 27;

    // Mixer
    pub const NOISE_LEVEL: u32 = 28;
    pub const CP3_DRIVE: u32 = 29;

    // Dual 24 dB Ladder Filters
    pub const FILTER_ROUTING: u32 = 30;
    pub const CUTOFF: u32 = 31;
    pub const FILTER_SPACING: u32 = 32;
    pub const RESONANCE_1: u32 = 33;
    pub const RESONANCE_2: u32 = 34;
    pub const FILTER_ENV_AMT: u32 = 35;
    pub const KB_TRACK: u32 = 36;

    // Filter EG
    pub const FILTER_ATTACK: u32 = 40;
    pub const FILTER_DECAY: u32 = 41;
    pub const FILTER_SUSTAIN: u32 = 42;
    pub const FILTER_RELEASE: u32 = 43;

    // Amp EG
    pub const AMP_ATTACK: u32 = 44;
    pub const AMP_DECAY: u32 = 45;
    pub const AMP_SUSTAIN: u32 = 46;
    pub const AMP_RELEASE: u32 = 47;

    // Modulation LFO
    pub const LFO_RATE: u32 = 50;
    pub const LFO_SHAPE: u32 = 51;
    pub const LFO_PITCH_MOD: u32 = 52;
    pub const LFO_CUTOFF_MOD: u32 = 53;
    pub const LFO_PW_MOD: u32 = 54;

    // Stereo BBD Delay
    pub const DELAY_TIME: u32 = 60;
    pub const DELAY_SPACING: u32 = 61;
    pub const DELAY_FEEDBACK: u32 = 62;
    pub const DELAY_MIX: u32 = 63;
    pub const DELAY_MODE: u32 = 64;

    // Semi-Modular Patchbay (4 panel-exposed slots; 3 params per slot)
    pub const PATCH1_SRC: u32 = 70;
    pub const PATCH1_DST: u32 = 71;
    pub const PATCH1_AMT: u32 = 72;
    pub const PATCH2_SRC: u32 = 73;
    pub const PATCH2_DST: u32 = 74;
    pub const PATCH2_AMT: u32 = 75;
    pub const PATCH3_SRC: u32 = 76;
    pub const PATCH3_DST: u32 = 77;
    pub const PATCH3_AMT: u32 = 78;
    pub const PATCH4_SRC: u32 = 79;
    pub const PATCH4_DST: u32 = 80;
    pub const PATCH4_AMT: u32 = 81;
}

const OFF_ON: [&str; 2] = ["Off", "On"];
const DELAY_MODES: [&str; 2] = ["Stereo", "Ping-Pong"];

pub struct Matriarch {
    engine: Option<Box<Engine>>,
    voice_limit: usize,
}

fn settings_from(params: &Params) -> Settings {
    let p = |pid| params.get(pid) as f32;
    let mut patch_cords = [PatchCord::EMPTY; MAX_PATCH_CORDS];
    let slots = [
        (id::PATCH1_SRC, id::PATCH1_DST, id::PATCH1_AMT),
        (id::PATCH2_SRC, id::PATCH2_DST, id::PATCH2_AMT),
        (id::PATCH3_SRC, id::PATCH3_DST, id::PATCH3_AMT),
        (id::PATCH4_SRC, id::PATCH4_DST, id::PATCH4_AMT),
    ];
    for (idx, (s, d, a)) in slots.into_iter().enumerate() {
        patch_cords[idx] = PatchCord::new(PatchSource::from_value(p(s)), PatchDest::from_value(p(d)), p(a));
    }

    Settings {
        paraphony: ParaphonyMode::from_value(p(id::PARAPHONY)),
        trig_mode: TrigMode::from_value(p(id::TRIG_MODE)),
        glide_s: p(id::GLIDE),
        volume_db: p(id::VOLUME),
        pitch_bend_range: p(id::PITCH_BEND_RANGE),
        velocity_sens: p(id::VELOCITY),

        osc: [
            OscSettings {
                waveform: OscWaveform::from_value(p(id::OSC1_WAVE)),
                octave: OscOctave::from_value(p(id::OSC1_OCTAVE)),
                tune_semitones: 0.0,
                hard_sync: false,
                level: p(id::OSC1_LEVEL),
            },
            OscSettings {
                waveform: OscWaveform::from_value(p(id::OSC2_WAVE)),
                octave: OscOctave::from_value(p(id::OSC2_OCTAVE)),
                tune_semitones: p(id::OSC2_TUNE),
                hard_sync: p(id::OSC2_SYNC) >= 0.5,
                level: p(id::OSC2_LEVEL),
            },
            OscSettings {
                waveform: OscWaveform::from_value(p(id::OSC3_WAVE)),
                octave: OscOctave::from_value(p(id::OSC3_OCTAVE)),
                tune_semitones: p(id::OSC3_TUNE),
                hard_sync: p(id::OSC3_SYNC) >= 0.5,
                level: p(id::OSC3_LEVEL),
            },
            OscSettings {
                waveform: OscWaveform::from_value(p(id::OSC4_WAVE)),
                octave: OscOctave::from_value(p(id::OSC4_OCTAVE)),
                tune_semitones: p(id::OSC4_TUNE),
                hard_sync: p(id::OSC4_SYNC) >= 0.5,
                level: p(id::OSC4_LEVEL),
            },
        ],
        noise_level: p(id::NOISE_LEVEL),
        cp3_drive: p(id::CP3_DRIVE),

        filter_routing: FilterRouting::from_value(p(id::FILTER_ROUTING)),
        cutoff_hz: p(id::CUTOFF),
        filter_spacing_st: p(id::FILTER_SPACING),
        resonance_1: p(id::RESONANCE_1),
        resonance_2: p(id::RESONANCE_2),
        filter_env_amount: p(id::FILTER_ENV_AMT),
        kb_track: p(id::KB_TRACK),

        filter_attack_s: p(id::FILTER_ATTACK),
        filter_decay_s: p(id::FILTER_DECAY),
        filter_sustain: p(id::FILTER_SUSTAIN),
        filter_release_s: p(id::FILTER_RELEASE),

        amp_attack_s: p(id::AMP_ATTACK),
        amp_decay_s: p(id::AMP_DECAY),
        amp_sustain: p(id::AMP_SUSTAIN),
        amp_release_s: p(id::AMP_RELEASE),

        lfo_rate_hz: p(id::LFO_RATE),
        lfo_shape: LfoShape::from_value(p(id::LFO_SHAPE)),
        lfo_pitch_mod: p(id::LFO_PITCH_MOD),
        lfo_cutoff_mod: p(id::LFO_CUTOFF_MOD),
        lfo_pw_mod: p(id::LFO_PW_MOD),

        delay_time_ms: p(id::DELAY_TIME),
        delay_spacing: p(id::DELAY_SPACING),
        delay_feedback: p(id::DELAY_FEEDBACK),
        delay_mix: p(id::DELAY_MIX),
        delay_ping_pong: p(id::DELAY_MODE) >= 0.5,

        patch_cords,
    }
}

fn core_note(n: Note) -> oscairn_matriarch_core::Note {
    oscairn_matriarch_core::Note { id: n.id, port: n.port, channel: n.channel, key: n.key }
}

fn end(block: &mut Block, note: oscairn_matriarch_core::Note, at: usize) {
    block.note_end(Note { id: note.id, port: note.port, channel: note.channel, key: note.key }, at as u32);
}

impl Matriarch {
    fn current(&mut self, params: &Params) -> Option<&mut Engine> {
        let engine = self.engine.as_deref_mut()?;
        engine.set(settings_from(params));
        Some(engine)
    }
}

impl Plugin for Matriarch {
    const DESCRIPTOR: Descriptor = Descriptor {
        id: c"org.oscairn.matriarch",
        name: c"Oscairn Matriarch",
        vendor: c"Oscairn",
        url: c"https://github.com/oscairn/matriarch",
        version: match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
            Ok(v) => v,
            Err(_) => panic!("a version with a NUL"),
        },
        description: c"Semi-modular 4-voice paraphonic analog synthesizer with dual ladder filters, patchbay, and stereo BBD delay",
        features: &[c"instrument", c"synthesizer", c"analog", c"stereo"],
    };

    const PARAMS: &'static [Param] = &[
        // Play & Global
        Param::new(id::PARAPHONY, "Paraphony", 0.0, 2.0, 2.0).labels(&ParaphonyMode::NAMES).module("Play").priority(1),
        Param::new(id::TRIG_MODE, "Trig Mode", 0.0, 1.0, 0.0).labels(&TrigMode::NAMES).module("Play").priority(10),
        Param::new(id::GLIDE, "Glide", 0.0, 2.0, 0.0).unit("s").module("Play").priority(11),
        Param::new(id::VOLUME, "Volume", -48.0, 12.0, -3.0).unit("dB").module("Play").role(OSCAIRN_ROLE_LEVEL).priority(2),
        Param::new(id::PITCH_BEND_RANGE, "Pitch Bend Range", 0.0, 24.0, 2.0).stepped().unit("st").module("Play").priority(30),
        Param::new(id::VELOCITY, "Velocity", 0.0, 1.0, 0.4).module("Play").priority(25),
        // Osc 1
        Param::new(id::OSC1_WAVE, "Osc 1 Wave", 0.0, 3.0, 1.0).labels(&OscWaveform::NAMES).module("Osc 1").priority(12),
        Param::new(id::OSC1_OCTAVE, "Osc 1 Octave", 0.0, 3.0, 1.0).labels(&OscOctave::NAMES).module("Osc 1").priority(13),
        Param::new(id::OSC1_LEVEL, "Osc 1 Level", 0.0, 1.0, 0.65).module("Osc 1").priority(14),
        // Osc 2
        Param::new(id::OSC2_WAVE, "Osc 2 Wave", 0.0, 3.0, 1.0).labels(&OscWaveform::NAMES).module("Osc 2").priority(15),
        Param::new(id::OSC2_OCTAVE, "Osc 2 Octave", 0.0, 3.0, 1.0).labels(&OscOctave::NAMES).module("Osc 2").priority(16),
        Param::new(id::OSC2_TUNE, "Osc 2 Tune", -7.0, 7.0, 0.08).unit("st").module("Osc 2").priority(17),
        Param::new(id::OSC2_SYNC, "Sync 2->1", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Osc 2").priority(31),
        Param::new(id::OSC2_LEVEL, "Osc 2 Level", 0.0, 1.0, 0.55).module("Osc 2").priority(18),
        // Osc 3
        Param::new(id::OSC3_WAVE, "Osc 3 Wave", 0.0, 3.0, 1.0).labels(&OscWaveform::NAMES).module("Osc 3").priority(32),
        Param::new(id::OSC3_OCTAVE, "Osc 3 Octave", 0.0, 3.0, 1.0).labels(&OscOctave::NAMES).module("Osc 3").priority(33),
        Param::new(id::OSC3_TUNE, "Osc 3 Tune", -7.0, 7.0, 0.0).unit("st").module("Osc 3").priority(34),
        Param::new(id::OSC3_SYNC, "Sync 3->2", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Osc 3").priority(35),
        Param::new(id::OSC3_LEVEL, "Osc 3 Level", 0.0, 1.0, 0.0).module("Osc 3").priority(36),
        // Osc 4
        Param::new(id::OSC4_WAVE, "Osc 4 Wave", 0.0, 3.0, 1.0).labels(&OscWaveform::NAMES).module("Osc 4").priority(37),
        Param::new(id::OSC4_OCTAVE, "Osc 4 Octave", 0.0, 3.0, 1.0).labels(&OscOctave::NAMES).module("Osc 4").priority(38),
        Param::new(id::OSC4_TUNE, "Osc 4 Tune", -7.0, 7.0, 0.0).unit("st").module("Osc 4").priority(39),
        Param::new(id::OSC4_SYNC, "Sync 4->3", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Osc 4").priority(40),
        Param::new(id::OSC4_LEVEL, "Osc 4 Level", 0.0, 1.0, 0.0).module("Osc 4").priority(41),
        // Mixer
        Param::new(id::NOISE_LEVEL, "Noise Level", 0.0, 1.0, 0.0).module("Mixer").priority(42),
        Param::new(id::CP3_DRIVE, "CP3 Drive", 0.0, 1.0, 0.25).module("Mixer").priority(8),
        // Dual Ladder Filters
        Param::new(id::FILTER_ROUTING, "Filter Mode", 0.0, 2.0, 0.0).labels(&FilterRouting::NAMES).module("Filter").priority(6),
        Param::new(id::CUTOFF, "Cutoff", 20.0, 18000.0, 1800.0).unit("Hz").module("Filter").role(OSCAIRN_ROLE_CUTOFF).priority(3),
        Param::new(id::FILTER_SPACING, "Filter Spacing", -48.0, 48.0, 0.0).unit("st").module("Filter").priority(7),
        Param::new(id::RESONANCE_1, "Resonance 1", 0.0, 1.0, 0.2).module("Filter").role(OSCAIRN_ROLE_RESONANCE).priority(4),
        Param::new(id::RESONANCE_2, "Resonance 2", 0.0, 1.0, 0.2).module("Filter").priority(5),
        Param::new(id::FILTER_ENV_AMT, "Filter Env Amt", -1.0, 1.0, 0.45).module("Filter").priority(9),
        Param::new(id::KB_TRACK, "KB Track", 0.0, 1.0, 0.5).module("Filter").priority(26),
        // Filter EG
        Param::new(id::FILTER_ATTACK, "Filter Attack", 0.001, 10.0, 0.01).unit("s").module("Filter EG").priority(19),
        Param::new(id::FILTER_DECAY, "Filter Decay", 0.001, 10.0, 0.35).unit("s").module("Filter EG").priority(20),
        Param::new(id::FILTER_SUSTAIN, "Filter Sustain", 0.0, 1.0, 0.35).module("Filter EG").priority(21),
        Param::new(id::FILTER_RELEASE, "Filter Release", 0.001, 10.0, 0.4).unit("s").module("Filter EG").priority(22),
        // Amp EG
        Param::new(id::AMP_ATTACK, "Amp Attack", 0.001, 10.0, 0.005).unit("s").module("Amp EG").priority(23),
        Param::new(id::AMP_DECAY, "Amp Decay", 0.001, 10.0, 0.25).unit("s").module("Amp EG").priority(24),
        Param::new(id::AMP_SUSTAIN, "Amp Sustain", 0.0, 1.0, 0.8).module("Amp EG").priority(27),
        Param::new(id::AMP_RELEASE, "Amp Release", 0.001, 10.0, 0.35).unit("s").module("Amp EG").priority(28),
        // Modulation LFO
        Param::new(id::LFO_RATE, "LFO Rate", 0.05, 30.0, 3.5).unit("Hz").module("LFO").priority(43),
        Param::new(id::LFO_SHAPE, "LFO Shape", 0.0, 4.0, 0.0).labels(&LfoShape::NAMES).module("LFO").priority(44),
        Param::new(id::LFO_PITCH_MOD, "LFO Pitch Mod", 0.0, 1.0, 0.0).module("LFO").priority(45),
        Param::new(id::LFO_CUTOFF_MOD, "LFO Cutoff Mod", 0.0, 1.0, 0.0).module("LFO").priority(46),
        Param::new(id::LFO_PW_MOD, "LFO PW Mod", 0.0, 1.0, 0.0).module("LFO").priority(47),
        // Stereo BBD Delay
        Param::new(id::DELAY_TIME, "Delay Time", 15.0, 680.0, 280.0).unit("ms").module("Delay").priority(29),
        Param::new(id::DELAY_SPACING, "Delay Spacing", -0.5, 0.5, 0.08).module("Delay").priority(48),
        Param::new(id::DELAY_FEEDBACK, "Delay Feedback", 0.0, 0.98, 0.35).module("Delay").priority(49),
        Param::new(id::DELAY_MIX, "Delay Mix", 0.0, 1.0, 0.2).module("Delay").priority(50),
        Param::new(id::DELAY_MODE, "Delay Mode", 0.0, 1.0, 0.0).labels(&DELAY_MODES).module("Delay").priority(51),
        // Semi-Modular Patchbay (4 slots)
        Param::new(id::PATCH1_SRC, "Patch 1 Src", 0.0, 11.0, 0.0).labels(&PatchSource::NAMES).module("Patchbay").priority(52),
        Param::new(id::PATCH1_DST, "Patch 1 Dst", 0.0, 8.0, 0.0).labels(&PatchDest::NAMES).module("Patchbay").priority(53),
        Param::new(id::PATCH1_AMT, "Patch 1 Amt", -1.0, 1.0, 0.0).module("Patchbay").priority(54),
        Param::new(id::PATCH2_SRC, "Patch 2 Src", 0.0, 11.0, 0.0).labels(&PatchSource::NAMES).module("Patchbay").priority(55),
        Param::new(id::PATCH2_DST, "Patch 2 Dst", 0.0, 8.0, 0.0).labels(&PatchDest::NAMES).module("Patchbay").priority(56),
        Param::new(id::PATCH2_AMT, "Patch 2 Amt", -1.0, 1.0, 0.0).module("Patchbay").priority(57),
        Param::new(id::PATCH3_SRC, "Patch 3 Src", 0.0, 11.0, 0.0).labels(&PatchSource::NAMES).module("Patchbay").priority(58),
        Param::new(id::PATCH3_DST, "Patch 3 Dst", 0.0, 8.0, 0.0).labels(&PatchDest::NAMES).module("Patchbay").priority(59),
        Param::new(id::PATCH3_AMT, "Patch 3 Amt", -1.0, 1.0, 0.0).module("Patchbay").priority(60),
        Param::new(id::PATCH4_SRC, "Patch 4 Src", 0.0, 11.0, 0.0).labels(&PatchSource::NAMES).module("Patchbay").priority(61),
        Param::new(id::PATCH4_DST, "Patch 4 Dst", 0.0, 8.0, 0.0).labels(&PatchDest::NAMES).module("Patchbay").priority(62),
        Param::new(id::PATCH4_AMT, "Patch 4 Amt", -1.0, 1.0, 0.0).module("Patchbay").priority(63),
    ];

    const AUDIO_OUTPUTS: &'static [AudioPort] = &[AudioPort::STEREO];
    const NOTE_INPUTS: &'static [NotePort] = &[NotePort::CLAP_AND_MIDI];
    const DECLARES_MEMORY: bool = true;
    const VOICE_BUDGET: bool = true;
    const HONORS_VOLUME: bool = true;

    fn new(_host: Host) -> Self {
        Self { engine: None, voice_limit: 0 }
    }

    fn accepts_rate(rate: f64) -> bool {
        (8_000.0..=384_000.0).contains(&rate)
    }

    fn activate(&mut self, rate: f64, _max_frames: u32) {
        let mut engine = Box::new(Engine::new(rate as f32, Settings::default()));
        engine.set_voice_limit(self.voice_limit);
        self.engine = Some(engine);
    }

    fn deactivate(&mut self) {
        self.engine = None;
    }

    fn reset(&mut self) {
        if let Some(engine) = &mut self.engine {
            engine.reset();
        }
    }

    fn event(&mut self, event: &Event, block: &mut Block) {
        let Some(engine) = self.current(block.params()) else {
            return;
        };
        match *event {
            Event::NoteOn { note, velocity } => engine.note_on(core_note(note), velocity as f32, |n| end(block, n, 0)),
            Event::NoteOff { note, velocity } => engine.note_off(core_note(note), velocity as f32),
            Event::Choke(note) => engine.choke(core_note(note)),
            Event::Expression { note, kind: CLAP_NOTE_EXPRESSION_TUNING, value } => engine.set_note_tuning(core_note(note), value as f32),
            Event::Expression { note, kind: CLAP_NOTE_EXPRESSION_VOLUME, value } => engine.set_note_volume(core_note(note), value as f32),
            Event::Midi { data: [status, lsb, msb], .. } if status & 0xf0 == 0xe0 => {
                let raw = (i32::from(msb & 0x7f) << 7) | i32::from(lsb & 0x7f);
                engine.pitch_bend((raw - 8192) as f32 / 8192.0);
            }
            Event::Midi { data: [status, controller, value], .. } if status & 0xf0 == 0xb0 => {
                let channel = core_note(Note { channel: i16::from(status & 0x0f), ..Note::ANY });
                match controller {
                    1 => engine.mod_wheel(f32::from(value) / 127.0),
                    64 => engine.pedal(f32::from(value) / 127.0),
                    120 => engine.choke(channel),
                    121 => {
                        engine.pedal(0.0);
                        engine.mod_wheel(0.0);
                        engine.pitch_bend(0.0);
                    }
                    123 => engine.note_off(channel, 0.0),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn render(&mut self, block: &mut Block) {
        let frames = block.frames();
        let Some(engine) = self.current(block.params()) else {
            return;
        };
        let mut over = [oscairn_matriarch_core::Note::NONE; Engine::VOICES];
        let mut count = 0;
        if let Some([left, right]) = block.outputs::<2>(0) {
            engine.render(left, right, |n| {
                if count < over.len() {
                    over[count] = n;
                    count += 1;
                }
            });
        }
        for n in &over[..count] {
            end(block, *n, frames);
        }
    }

    fn status(&self, _input_silent: bool) -> Status {
        if self.engine.as_ref().is_none_or(|e| e.quiet()) {
            Status::Sleep
        } else {
            Status::Continue
        }
    }

    fn save(&self, _body: &mut Vec<u8>) {}

    fn load(&mut self, _version: u32, _body: &[u8], _params: &Params) -> Result<(), String> {
        Ok(())
    }

    fn memory(&self, rate: f64, _max_frames: u32) -> Option<Memory> {
        Some(Memory {
            shared_bytes: 0,
            context_bytes: (std::mem::size_of::<Engine>() + BbdDelay::buffer_bytes(rate as f32, &Calibration::default())) as u64,
            asset_bytes: 0,
        })
    }

    fn set_voice_limits(&mut self, limit: u32, contexts: &[VoiceContext]) {
        let mut cap = limit;
        for c in contexts {
            if c.limit > 0 && (cap == 0 || c.limit < cap) {
                cap = c.limit;
            }
        }
        self.voice_limit = cap as usize;
        if let Some(engine) = &mut self.engine {
            engine.set_voice_limit(self.voice_limit);
        }
    }

    fn active_voices(&self) -> (u32, f64) {
        (self.engine.as_ref().map_or(0, |e| e.sounding() as u32), 0.0)
    }

    fn voice_notes(&self, out: &mut [VoiceNote]) -> usize {
        let Some(engine) = &self.engine else {
            return 0;
        };
        let mut n = 0;
        for (slot, (note, loudness)) in out.iter_mut().zip(engine.active_notes()) {
            *slot = VoiceNote { note_id: note.id, port_index: note.port, channel: note.channel, key: note.key, voices: 1, loudness };
            n += 1;
        }
        n
    }
}

static FACTORY: Factory = Factory::new(&[Class::of::<Matriarch>()]);

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    // SAFETY: the host passes a NUL-terminated factory id.
    unsafe { FACTORY.get(id) }
}

/// The CLAP entry point.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static clap_entry: clap_plugin_entry =
    clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(Factory::init), deinit: Some(Factory::deinit), get_factory: Some(get_factory) };
