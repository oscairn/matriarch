// SPDX-License-Identifier: AGPL-3.0-or-later
//! Oscairn Matriarch as a CLAP instrument on the Oscairn plugin SDK: panel parameters,
//! patch jacks and patchbay slots, paraphonic notes, the arpeggiator and step sequencer, pitch bend, mod wheel,
//! aftertouch, pedals,
//! `oscairn.voice-budget`, and deterministic state save/load around `oscairn-matriarch-core`.

use oscairn_matriarch_core::params::{Sweep, ARP_DIVISIONS, HPF_SWEEP, LFO_RANGES, UTIL_LFO_SWEEP};
use oscairn_matriarch_core::seq::{SEQ_STEPS, STEP_NOTES};
use oscairn_matriarch_core::{
    ArpMode, ArpSource, BbdDelay, Calibration, Engine, FilterRouting, JackIn, JackOut, LfoShape, OscOctave, OscSettings, OscWaveform, Panel, ParaphonyMode,
    PatchCord, PatchDest, PatchSource, PitchAssign, Sequence, Sequencer, Settings, Step, TrigMode, VcaMode, MAX_PATCH_CORDS,
};
use oscairn_plugin::clap_sys::entry::clap_plugin_entry;
use oscairn_plugin::clap_sys::events::{CLAP_NOTE_EXPRESSION_PRESSURE, CLAP_NOTE_EXPRESSION_TUNING, CLAP_NOTE_EXPRESSION_VOLUME, CLAP_TRANSPORT_HAS_TEMPO};
use oscairn_plugin::clap_sys::ext::params::CLAP_PARAM_RESCAN_VALUES;
use oscairn_plugin::sys::oscairn_field::{OSCAIRN_FIELD_ATTACK, OSCAIRN_FIELD_DECAY, OSCAIRN_FIELD_RELEASE, OSCAIRN_FIELD_SUSTAIN};
use oscairn_plugin::sys::oscairn_role::{OSCAIRN_ROLE_CUTOFF, OSCAIRN_ROLE_LEVEL, OSCAIRN_ROLE_RESONANCE};
use oscairn_plugin::sys::oscairn_widget::OSCAIRN_WIDGET_KNOB;
use oscairn_plugin::{
    write_state, AudioPort, Block, Class, Descriptor, Event, Factory, Host, Memory, Note, NotePort, Param, Params, Plugin, Status, VoiceContext, VoiceNote,
    CLAP_VERSION,
};
use std::ffi::{c_char, c_void, CStr};
use std::sync::Arc;

mod denormals;
pub mod lights;
use denormals::Ftz;
use lights::Lights;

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

    // From here on: after 0.1.x. A state names these only when they are off their defaults.
    pub const FIRST_LATER: u32 = 90;

    // Arp
    pub const ARP_PLAY: u32 = 90;
    pub const ARP_MODE: u32 = 91;
    pub const ARP_OCTAVES: u32 = 92;
    pub const ARP_HOLD: u32 = 93;
    pub const ARP_RATE: u32 = 94;
    pub const ARP_DIVISION: u32 = 95;
    pub const ARP_SWING: u32 = 96;
    pub const ARP_GATE: u32 = 97;
    pub const ARP_CLOCK: u32 = 98;

    // Modulation
    pub const LFO_RANGE: u32 = 100;
    pub const LFO_SHAPE_SET: u32 = 101;
    pub const LFO_PITCH_ASSIGN: u32 = 102;
    pub const WHEEL_MODE: u32 = 103;

    // Utilities
    pub const UTIL_LFO_RATE: u32 = 104;
    pub const HPF_CUTOFF: u32 = 105;
    pub const ATTEN_1: u32 = 106;
    pub const ATTEN_2: u32 = 107;
    pub const ATTEN_3: u32 = 108;
    pub const VCA_MODE: u32 = 109;

    // Oscillators
    pub const OSC1_WIDTH: u32 = 110;
    pub const OSC2_WIDTH: u32 = 111;
    pub const OSC3_WIDTH: u32 = 112;
    pub const OSC4_WIDTH: u32 = 113;
    pub const SYNC_ENABLE: u32 = 114;

    // Filters, tuning, delay
    pub const PARALLEL_VCF_1: u32 = 115;
    pub const FINE_TUNE: u32 = 116;
    pub const DELAY_SYNC: u32 = 117;

    // Sequencer
    pub const ARP_SOURCE: u32 = 120;
    pub const SEQ_LENGTH: u32 = 121;
    // Buttons that act on being set to On and go back to Off by themselves.
    pub const SEQ_REST: u32 = 122;
    pub const SEQ_TIE: u32 = 123;
    pub const SEQ_RATCHET: u32 = 124;
    pub const SEQ_CLEAR: u32 = 125;
    pub const TAP_TEMPO: u32 = 126;

    /// The input jacks: this and [`JackIn`](oscairn_matriarch_core::JackIn)'s number.
    pub const JACKS: u32 = 200;
}

const OFF_ON: [&str; 2] = ["Off", "On"];
const DELAY_MODES: [&str; 2] = ["Stereo", "Ping-Pong"];
const WIDTHS: [&str; 2] = ["Square", "Narrow"];

const fn names<const N: usize>(table: &[(&'static str, f32); N]) -> [&'static str; N] {
    let mut out = [""; N];
    let mut i = 0;
    while i < N {
        out[i] = table[i].0;
        i += 1;
    }
    out
}

/// The panel section each input jack is in, in [`JackIn`]'s order.
const fn jack_module(jack: JackIn) -> &'static str {
    match jack as usize {
        0..=3 => "Arp",
        4..=5 => "LFO",
        6..=12 => "Utilities 1",
        13..=24 => "Oscillators",
        25..=29 => "Mixer",
        30..=35 => "Filter",
        36..=46 => "Utilities 2",
        47..=50 => "Envelopes",
        _ => "Delay",
    }
}

const ARP_STEPS: [&str; ARP_DIVISIONS.len()] = names(&ARP_DIVISIONS);
const LFO_RANGE_NAMES: [&str; LFO_RANGES.len()] = names(&LFO_RANGES);

/// The rich views the host draws as a curve to drag.
const FILTER_ENVELOPE: u32 = 1;
const AMP_ENVELOPE: u32 = 2;

/// The controls: every parameter but the jacks.
const PANEL: &[Param] = &[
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
    Param::new(id::FILTER_ATTACK, "Filter Attack", 0.001, 10.0, 0.01).unit("s").module("Filter EG").priority(19).widget(OSCAIRN_WIDGET_KNOB).view(
        FILTER_ENVELOPE,
        OSCAIRN_FIELD_ATTACK,
        0,
    ),
    Param::new(id::FILTER_DECAY, "Filter Decay", 0.001, 10.0, 0.35).unit("s").module("Filter EG").priority(20).widget(OSCAIRN_WIDGET_KNOB).view(
        FILTER_ENVELOPE,
        OSCAIRN_FIELD_DECAY,
        0,
    ),
    Param::new(id::FILTER_SUSTAIN, "Filter Sustain", 0.0, 1.0, 0.35).module("Filter EG").priority(21).widget(OSCAIRN_WIDGET_KNOB).view(
        FILTER_ENVELOPE,
        OSCAIRN_FIELD_SUSTAIN,
        0,
    ),
    Param::new(id::FILTER_RELEASE, "Filter Release", 0.001, 10.0, 0.4).unit("s").module("Filter EG").priority(22).widget(OSCAIRN_WIDGET_KNOB).view(
        FILTER_ENVELOPE,
        OSCAIRN_FIELD_RELEASE,
        0,
    ),
    // Amp EG
    Param::new(id::AMP_ATTACK, "Amp Attack", 0.001, 10.0, 0.005).unit("s").module("Amp EG").priority(23).widget(OSCAIRN_WIDGET_KNOB).view(
        AMP_ENVELOPE,
        OSCAIRN_FIELD_ATTACK,
        0,
    ),
    Param::new(id::AMP_DECAY, "Amp Decay", 0.001, 10.0, 0.25).unit("s").module("Amp EG").priority(24).widget(OSCAIRN_WIDGET_KNOB).view(
        AMP_ENVELOPE,
        OSCAIRN_FIELD_DECAY,
        0,
    ),
    Param::new(id::AMP_SUSTAIN, "Amp Sustain", 0.0, 1.0, 0.8).module("Amp EG").priority(27).widget(OSCAIRN_WIDGET_KNOB).view(
        AMP_ENVELOPE,
        OSCAIRN_FIELD_SUSTAIN,
        0,
    ),
    Param::new(id::AMP_RELEASE, "Amp Release", 0.001, 10.0, 0.35).unit("s").module("Amp EG").priority(28).widget(OSCAIRN_WIDGET_KNOB).view(
        AMP_ENVELOPE,
        OSCAIRN_FIELD_RELEASE,
        0,
    ),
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
    // Arp
    Param::new(id::ARP_PLAY, "Arp Play", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(64),
    Param::new(id::ARP_MODE, "Arp Direction", 0.0, 2.0, 0.0).labels(&ArpMode::NAMES).module("Arp").priority(66),
    Param::new(id::ARP_OCTAVES, "Arp Octaves", 1.0, 4.0, 1.0).stepped().module("Arp").priority(67),
    Param::new(id::ARP_HOLD, "Arp Hold", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(65),
    Param::new(id::ARP_RATE, "Arp Rate", 20.0, 280.0, 120.0).unit("BPM").module("Arp").priority(68),
    Param::new(id::ARP_DIVISION, "Arp Step", 0.0, 8.0, 6.0).labels(&ARP_STEPS).module("Arp").priority(69),
    Param::new(id::ARP_SWING, "Arp Swing", 50.0, 75.0, 50.0).unit("%").module("Arp").priority(70),
    Param::new(id::ARP_GATE, "Arp Gate Length", 0.05, 1.0, 0.5).module("Arp").priority(71),
    Param::new(id::ARP_CLOCK, "Arp Clock", 0.0, 1.0, 0.0).labels(&["Internal", "Host"]).module("Arp").priority(72),
    // Modulation
    Param::new(id::LFO_RANGE, "LFO Range", 0.0, 2.0, 0.0).labels(&LFO_RANGE_NAMES).module("LFO").priority(73),
    Param::new(id::LFO_SHAPE_SET, "LFO Shape Set", 0.0, 1.0, 0.0).labels(&["Tri/Saw/S&H", "Stair/Ramp/Rnd"]).module("LFO").priority(74),
    Param::new(id::LFO_PITCH_ASSIGN, "Pitch Mod Assign", 0.0, 2.0, 0.0).labels(&PitchAssign::NAMES).module("LFO").priority(75),
    Param::new(id::WHEEL_MODE, "Mod Wheel Mode", 0.0, 1.0, 0.0).labels(&["Adds Vibrato", "Scales Mods"]).module("LFO").priority(76),
    // Utilities
    Param::new(id::UTIL_LFO_RATE, "Util LFO Rate", 0.0, 1.0, 0.4).module("Utilities 1").priority(77),
    Param::new(id::HPF_CUTOFF, "HPF Cutoff", 0.0, 1.0, 0.0).module("Utilities 1").priority(78),
    Param::new(id::ATTEN_1, "Atten 1", -1.0, 1.0, 0.0).module("Utilities 1").priority(79),
    Param::new(id::ATTEN_2, "Atten 2", -1.0, 1.0, 0.0).module("Utilities 2").priority(80),
    Param::new(id::ATTEN_3, "Atten 3", -1.0, 1.0, 0.0).module("Utilities 2").priority(81),
    Param::new(id::VCA_MODE, "VCA Mode", 0.0, 2.0, 0.0).labels(&VcaMode::NAMES).module("Utilities 2").priority(82),
    // Oscillators
    Param::new(id::OSC1_WIDTH, "Osc 1 Square", 0.0, 1.0, 0.0).labels(&WIDTHS).module("Osc 1").priority(83),
    Param::new(id::OSC2_WIDTH, "Osc 2 Square", 0.0, 1.0, 0.0).labels(&WIDTHS).module("Osc 2").priority(84),
    Param::new(id::OSC3_WIDTH, "Osc 3 Square", 0.0, 1.0, 0.0).labels(&WIDTHS).module("Osc 3").priority(85),
    Param::new(id::OSC4_WIDTH, "Osc 4 Square", 0.0, 1.0, 0.0).labels(&WIDTHS).module("Osc 4").priority(86),
    Param::new(id::SYNC_ENABLE, "Sync Enable", 0.0, 1.0, 1.0).labels(&OFF_ON).module("Osc 1").priority(87),
    // Filters, tuning, delay
    Param::new(id::PARALLEL_VCF_1, "Parallel VCF 1", 0.0, 1.0, 0.0).labels(&["Low Pass", "High Pass"]).module("Filter").priority(88),
    Param::new(id::FINE_TUNE, "Fine Tune", -1.0, 1.0, 0.0).unit("st").module("Play").priority(89),
    Param::new(id::DELAY_SYNC, "Delay Sync", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Delay").priority(90),
    // Sequencer
    Param::new(id::ARP_SOURCE, "Arp/Seq Mode", 0.0, 2.0, 0.0).labels(&ArpSource::NAMES).module("Arp").priority(91),
    Param::new(id::SEQ_LENGTH, "Seq Length", 1.0, SEQ_STEPS as f64, SEQ_STEPS as f64).stepped().module("Arp").priority(92),
    Param::new(id::SEQ_REST, "Seq Rest", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(93),
    Param::new(id::SEQ_TIE, "Seq Tie", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(94),
    Param::new(id::SEQ_RATCHET, "Seq Ratchet", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(95),
    Param::new(id::SEQ_CLEAR, "Seq Clear", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(96),
    Param::new(id::TAP_TEMPO, "Tap Tempo", 0.0, 1.0, 0.0).labels(&OFF_ON).module("Arp").priority(97),
];
const PANEL_COUNT: usize = PANEL.len();
static ALL_PARAMS: [Param; PANEL_COUNT + JackIn::COUNT] = {
    let mut all = [PANEL[0]; PANEL_COUNT + JackIn::COUNT];
    let mut i = 0;
    while i < all.len() {
        all[i] = if i < PANEL_COUNT {
            PANEL[i]
        } else {
            let n = i - PANEL_COUNT;
            Param::new(id::JACKS + n as u32, JackIn::NAMES[n], 0.0, (JackOut::COUNT - 1) as f64, 0.0)
                .labels(&JackOut::NAMES)
                .module(jack_module(JackIn::ALL[n]))
                .priority(100 + n as u32)
        };
        i += 1;
    }
    all
};

/// The knobs kept as 0 to 1 that read in Hz.
fn sweep(id: u32) -> Option<Sweep> {
    match id {
        id::UTIL_LFO_RATE => Some(UTIL_LFO_SWEEP),
        id::HPF_CUTOFF => Some(HPF_SWEEP),
        _ => None,
    }
}

pub struct Matriarch {
    host: Host,
    engine: Option<Box<Engine>>,
    voice_limit: usize,
    /// The engine's while there is none, for the next one to go on with.
    settings: Settings,
    seq: Sequencer,
    lights: Arc<Lights>,
}

/// The sequence in a state's body, which is empty with no sequence: a format number, the step count (u16), then each
/// step's note count, tie (0 or 1), ratchet, velocity and four keys. The saved numbers are the engine's own.
const SEQUENCE_FORMAT: u8 = 1;
const STEP_BYTES: usize = 4 + STEP_NOTES;

fn sequence_bytes(sequence: &Sequence) -> Vec<u8> {
    let steps = sequence.steps();
    if steps.is_empty() {
        return Vec::new();
    }
    let mut out = vec![SEQUENCE_FORMAT];
    out.extend_from_slice(&(steps.len() as u16).to_le_bytes());
    for s in steps {
        out.extend_from_slice(&[s.count, u8::from(s.tie), s.ratchet, s.velocity]);
        out.extend_from_slice(&s.keys);
    }
    out
}

fn sequence_from(body: &[u8]) -> Result<Sequence, String> {
    let mut sequence = Sequence::new();
    let Some((&format, rest)) = body.split_first() else { return Ok(sequence) };
    if format != SEQUENCE_FORMAT {
        return Err(format!("sequence format {format} is not one this build reads ({SEQUENCE_FORMAT})"));
    }
    let Some((&[low, high], steps)) = rest.split_first_chunk() else { return Err("sequence cut short".into()) };
    if steps.len() != usize::from(u16::from_le_bytes([low, high])) * STEP_BYTES {
        return Err("sequence of the wrong length".into());
    }
    for s in steps.chunks_exact(STEP_BYTES) {
        let step = Step { count: s[0], tie: s[1] != 0, ratchet: s[2], velocity: s[3], keys: [s[4], s[5], s[6], s[7]] };
        if !sequence.push(step) {
            return Err("a step the sequencer cannot hold".into());
        }
    }
    Ok(sequence)
}

/// `tempo`: the host's, in BPM, for an arpeggiator that follows it.
fn settings_from(params: &Params, tempo: Option<f32>) -> Settings {
    // By id in one pass: a search for each would grow with the square of the table.
    let mut values = [0.0f32; id::JACKS as usize];
    for (i, param) in PANEL.iter().enumerate() {
        values[param.id as usize] = params.at(i) as f32;
    }
    let p = |pid: u32| values[pid as usize];
    let on = |pid: u32| p(pid) >= 0.5;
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

        panel: Panel {
            arp_on: on(id::ARP_PLAY),
            arp_mode: ArpMode::from_value(p(id::ARP_MODE)),
            arp_octaves: p(id::ARP_OCTAVES).round() as u8,
            arp_hold: on(id::ARP_HOLD),
            arp_bpm: tempo.filter(|_| on(id::ARP_CLOCK)).unwrap_or(p(id::ARP_RATE)),
            arp_division: p(id::ARP_DIVISION).round() as u8,
            arp_swing: p(id::ARP_SWING),
            arp_gate: p(id::ARP_GATE),
            arp_source: ArpSource::from_value(p(id::ARP_SOURCE)),
            seq_length: p(id::SEQ_LENGTH).round() as u16,
            lfo_range: p(id::LFO_RANGE).round() as u8,
            lfo_second_set: on(id::LFO_SHAPE_SET),
            lfo_pitch_assign: PitchAssign::from_value(p(id::LFO_PITCH_ASSIGN)),
            wheel_scales_lfo: on(id::WHEEL_MODE),
            util_lfo_rate: p(id::UTIL_LFO_RATE),
            hpf_cutoff: p(id::HPF_CUTOFF),
            attenuators: [p(id::ATTEN_1), p(id::ATTEN_2), p(id::ATTEN_3)],
            vca_mode: VcaMode::from_value(p(id::VCA_MODE)),
            narrow: [on(id::OSC1_WIDTH), on(id::OSC2_WIDTH), on(id::OSC3_WIDTH), on(id::OSC4_WIDTH)],
            sync_enable: on(id::SYNC_ENABLE),
            fine_tune: p(id::FINE_TUNE),
            parallel_high_pass: on(id::PARALLEL_VCF_1),
            delay_sync: on(id::DELAY_SYNC),
            cables: std::array::from_fn(|n| JackOut::from_value(params.at(PANEL_COUNT + n) as f32)),
        },
    }
}

fn tempo(block: &Block) -> Option<f32> {
    let t = block.transport()?;
    (t.flags & CLAP_TRANSPORT_HAS_TEMPO != 0 && t.tempo > 0.0).then_some((t.tempo as f32).clamp(1.0, 999.0))
}

fn core_note(n: Note) -> oscairn_matriarch_core::Note {
    oscairn_matriarch_core::Note { id: n.id, port: n.port, channel: n.channel, key: n.key }
}

fn end(block: &mut Block, note: oscairn_matriarch_core::Note, at: usize) {
    block.note_end(Note { id: note.id, port: note.port, channel: note.channel, key: note.key }, at as u32);
}

impl Matriarch {
    fn sequencer(&self) -> &Sequencer {
        self.engine.as_ref().map_or(&self.seq, |e| e.sequencer())
    }

    fn current(&mut self, block: &Block) -> Option<&mut Engine> {
        let engine = self.engine.as_deref_mut()?;
        engine.set(settings_from(block.params(), tempo(block)));
        Some(engine)
    }

    /// Acts on a button and lets it go, so that a control that toggles presses it each time.
    fn press(&mut self, button: u32, block: &Block) {
        block.params().set(button, 0.0);
        self.host.request_callback();
        let Some(engine) = self.current(block) else { return };
        match button {
            id::SEQ_REST => engine.record_rest(),
            id::SEQ_TIE => engine.record_tie(),
            id::SEQ_RATCHET => engine.record_ratchet(),
            id::SEQ_CLEAR => engine.clear_sequence(),
            // The host's tempo, when the clock follows it, takes the taps' place.
            id::TAP_TEMPO if block.param(id::ARP_CLOCK) < 0.5 || tempo(block).is_none() => {
                if let Some(bpm) = engine.tap_tempo() {
                    block.params().set(id::ARP_RATE, f64::from(bpm));
                }
            }
            _ => {}
        }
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

    const PARAMS: &'static [Param] = &ALL_PARAMS;

    const AUDIO_OUTPUTS: &'static [AudioPort] = &[AudioPort::STEREO];
    const NOTE_INPUTS: &'static [NotePort] = &[NotePort::CLAP_AND_MIDI];
    const DECLARES_MEMORY: bool = true;
    const VOICE_BUDGET: bool = true;
    const HONORS_VOLUME: bool = true;

    fn new(host: Host) -> Self {
        Self { host, engine: None, voice_limit: 0, settings: Settings::default(), seq: Sequencer::default(), lights: Lights::new(host) }
    }

    fn accepts_rate(rate: f64) -> bool {
        (8_000.0..=384_000.0).contains(&rate)
    }

    fn activate(&mut self, rate: f64, _max_frames: u32) {
        let mut engine = Box::new(Engine::new(rate as f32, self.settings));
        engine.set_voice_limit(self.voice_limit);
        engine.set_sequencer(self.seq);
        self.engine = Some(engine);
    }

    fn deactivate(&mut self) {
        if let Some(engine) = self.engine.take() {
            self.settings = *engine.settings();
            self.seq = *engine.sequencer();
        }
    }

    /// A button went back to Off, or Tap set the rate.
    fn on_main_thread(&mut self) {
        self.host.rescan_params(CLAP_PARAM_RESCAN_VALUES);
    }

    fn reset(&mut self) {
        if let Some(engine) = &mut self.engine {
            engine.reset();
        }
    }

    fn event(&mut self, event: &Event, block: &mut Block) {
        if let Event::Param { id: button @ id::SEQ_REST..=id::TAP_TEMPO, value, note: Note::ANY } = *event {
            if value >= 0.5 {
                self.press(button, block);
            }
            return;
        }
        let Some(engine) = self.current(block) else {
            return;
        };
        match *event {
            Event::NoteOn { note, velocity } => engine.note_on(core_note(note), velocity as f32, |n| end(block, n, 0)),
            Event::NoteOff { note, velocity } => engine.note_off(core_note(note), velocity as f32),
            Event::Choke(note) => engine.choke(core_note(note)),
            Event::Expression { note, kind: CLAP_NOTE_EXPRESSION_TUNING, value } => engine.set_note_tuning(core_note(note), value as f32),
            Event::Expression { note, kind: CLAP_NOTE_EXPRESSION_VOLUME, value } => engine.set_note_volume(core_note(note), value as f32),
            Event::Expression { kind: CLAP_NOTE_EXPRESSION_PRESSURE, value, .. } => engine.aftertouch(value as f32),
            Event::Midi { data: [status, value, _], .. } if status & 0xf0 == 0xd0 => engine.aftertouch(f32::from(value & 0x7f) / 127.0),
            Event::Midi { data: [status, _, value], .. } if status & 0xf0 == 0xa0 => engine.aftertouch(f32::from(value & 0x7f) / 127.0),
            Event::Midi { data: [status, lsb, msb], .. } if status & 0xf0 == 0xe0 => {
                let raw = (i32::from(msb & 0x7f) << 7) | i32::from(lsb & 0x7f);
                engine.pitch_bend((raw - 8192) as f32 / 8192.0);
            }
            Event::Midi { data: [status, controller, value], .. } if status & 0xf0 == 0xb0 => {
                let channel = core_note(Note { channel: i16::from(status & 0x0f), ..Note::ANY });
                match controller {
                    1 => engine.mod_wheel(f32::from(value & 0x7f) / 127.0),
                    11 => engine.expression(f32::from(value & 0x7f) / 127.0),
                    64 => engine.pedal(f32::from(value & 0x7f) / 127.0),
                    120 => engine.choke(channel),
                    121 => {
                        engine.pedal(0.0);
                        engine.mod_wheel(0.0);
                        engine.aftertouch(0.0);
                        engine.expression(0.0);
                        engine.pitch_bend(0.0);
                    }
                    123 => {
                        engine.pedal(0.0);
                        engine.note_off(channel, 0.0);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn render(&mut self, block: &mut Block) {
        let _ftz = Ftz::new();
        let frames = block.frames();
        let Some(engine) = self.current(block) else {
            return;
        };
        let mut over = [oscairn_matriarch_core::Note::NONE; Engine::MAX_ENDS];
        let mut count = 0;
        if let Some([left, right]) = block.outputs::<2>(0) {
            engine.render(left, right, |n| {
                if count < over.len() {
                    over[count] = n;
                    count += 1;
                }
            });
        }
        let levels = engine.lfo_lights();
        self.lights.publish(levels, frames);
        for n in &over[..count] {
            end(block, *n, frames);
        }
    }

    fn status(&self, _input_silent: bool) -> Status {
        if self.engine.as_ref().is_none_or(|e| e.quiet() && !e.tapping()) && !self.lights.watched() {
            Status::Sleep
        } else {
            Status::Continue
        }
    }

    /// The crate's own format, naming the later parameters only when they are off their defaults, and with a body only
    /// when there is a sequence: a state from 0.1.x saves as the same bytes.
    fn save_state(&self, params: &Params, out: &mut Vec<u8>) -> bool {
        let named = |&(i, p): &(usize, &Param)| p.id < id::FIRST_LATER || params.at(i) != p.default;
        let values = Self::PARAMS.iter().enumerate().filter(named).map(|(i, p)| (p.id, params.at(i)));
        *out = write_state(Self::STATE_VERSION, values, &sequence_bytes(&self.sequencer().sequence));
        true
    }

    fn value_to_text(id: u32, value: f64) -> Result<String, ()> {
        let param = Self::PARAMS.iter().find(|p| p.id == id).ok_or(())?;
        Ok(match sweep(id) {
            Some(s) => format!("{:.2} Hz", s.hz(param.clamp(value) as f32)),
            None => param.text(value),
        })
    }

    fn text_to_value(id: u32, text: &str) -> Result<f64, ()> {
        let param = Self::PARAMS.iter().find(|p| p.id == id).ok_or(())?;
        match sweep(id) {
            Some(s) => {
                let hz: f32 = text.trim().trim_end_matches("Hz").trim().parse().map_err(|_| ())?;
                (hz > 0.0 && hz.is_finite()).then(|| param.clamp(f64::from(s.knob(hz)))).ok_or(())
            }
            None => param.parse(text).ok_or(()),
        }
    }

    fn load(&mut self, _version: u32, body: &[u8], _params: &Params) -> Result<(), String> {
        self.seq = Sequencer::new(sequence_from(body)?);
        if let Some(engine) = &mut self.engine {
            engine.set_sequencer(self.seq);
        }
        Ok(())
    }

    fn memory(&self, rate: f64, _max_frames: u32) -> Option<Memory> {
        if !Self::accepts_rate(rate) {
            return None;
        }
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

pub(crate) static FACTORY: Factory = Factory::new(&[Class::of::<Matriarch>()]);

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    // SAFETY: the host passes a NUL-terminated factory id.
    unsafe { lights::factory(id) }
}

/// The CLAP entry point.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static clap_entry: clap_plugin_entry =
    clap_plugin_entry { clap_version: CLAP_VERSION, init: Some(Factory::init), deinit: Some(Factory::deinit), get_factory: Some(get_factory) };

#[cfg(test)]
mod tests {
    use super::*;

    /// A plugin at its defaults, or with a 0.1.x state, plays the engine's old loop.
    #[test]
    fn the_defaults_are_the_engine_s() {
        let s = settings_from(&Params::new(Matriarch::PARAMS), Some(90.0));
        assert_eq!(s.panel, Panel::default());
    }
}
