// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration tests for `oscairn-matriarch` through its `clap_entry`, verifying zero audio-thread
//! allocations, paraphony, dual ladder filter modes, patchbay overrides, BBD delay, state round-trip,
//! `oscairn.voice-budget`, and `Layouts/matriarch.json` validation.

use oscairn_matriarch::{clap_entry, id, Matriarch};
use oscairn_matriarch_core::{JackIn, JackOut};
use oscairn_plugin::clap_sys::ext::params::{clap_plugin_params, CLAP_EXT_PARAMS, CLAP_PARAM_RESCAN_VALUES};
use oscairn_plugin::clap_sys::process::CLAP_PROCESS_SLEEP;
use oscairn_plugin::testing::{Harness, NoteEnd, Send};
use oscairn_plugin::{sys, Param, Plugin};
use serde_json::Value;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::CStr;
use std::path::Path;

const ID: &CStr = c"org.oscairn.matriarch";
const FRAMES: usize = 128;
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

struct Counting;
thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });

// SAFETY: forwards to the system allocator while counting audio-thread allocations.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        COUNT.with(|c| c.set(c.get() + 1));
        // SAFETY: caller's contract.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        COUNT.with(|c| c.set(c.get() + 1));
        // SAFETY: caller's contract.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Rig {
    h: Harness,
    out: [Vec<f32>; 2],
}

impl Rig {
    fn new() -> Self {
        Self { h: Harness::new(&clap_entry, ID, 48_000.0, FRAMES as u32).unwrap(), out: [vec![0.0; FRAMES], vec![0.0; FRAMES]] }
    }

    fn block(&mut self, events: &[Send]) -> (f32, bool, Vec<NoteEnd>) {
        let before = COUNT.with(Cell::get);
        let (status, ended) = self.h.process(&mut [], &mut self.out, events);
        let after = COUNT.with(Cell::get);
        assert_eq!(after, before, "the audio thread allocated or freed memory");
        let ended = ended.to_vec();
        assert!(self.out.iter().flatten().all(|x| x.is_finite()));
        (self.out.iter().flatten().fold(0.0, |m, x| m.max(x.abs())), status == CLAP_PROCESS_SLEEP, ended)
    }

    fn blocks(&mut self, n: usize) -> (f32, bool, Vec<NoteEnd>) {
        let mut all = (0.0f32, false, Vec::new());
        for _ in 0..n {
            let (peak, sleeps, ended) = self.block(&[]);
            all = (all.0.max(peak), sleeps, [all.2, ended].concat());
        }
        all
    }

    fn value(&self, pid: u32) -> f64 {
        // SAFETY: live plugin and valid CLAP params extension.
        unsafe {
            let params = self.h.extension::<clap_plugin_params>(CLAP_EXT_PARAMS.to_bytes_with_nul()).unwrap();
            let mut v = f64::NAN;
            assert!(params.get_value.unwrap()(self.h.plugin(), pid, &mut v));
            v
        }
    }
}

fn on(note_id: i32, key: i16, vel: f64) -> Send {
    Send::NoteOn { time: 0, id: note_id, key, velocity: vel }
}

fn off(note_id: i32, key: i16) -> Send {
    Send::NoteOff { time: 0, id: note_id, key }
}

#[test]
fn plays_notes_sleeps_when_quiet_and_never_allocates_on_audio_thread() {
    let mut r = Rig::new();
    let (peak0, sleeps0, _) = r.block(&[]);
    assert_eq!(peak0, 0.0);
    assert!(sleeps0, "idle plugin should sleep");

    let (peak, sleeps, _) =
        r.block(&[Send::Param { time: 0, id: id::DELAY_MIX, value: 0.0 }, Send::Param { time: 0, id: id::AMP_RELEASE, value: 0.02 }, on(1, 60, 0.8)]);
    assert!(peak > 0.02, "note-on should produce sound, got peak={peak}");
    assert!(!sleeps);

    r.block(&[off(1, 60)]);
    let (_, sleeps_end, ended) = r.blocks(60);
    assert!(sleeps_end, "plugin should sleep after release");
    assert!(ended.iter().any(|e| e.id == 1), "host should receive note_end");
}

#[test]
fn paraphony_1_2_4_voice_modes_work_over_clap() {
    for (mode, expected_steals) in [(0.0, 3), (1.0, 2), (2.0, 0)] {
        let mut r = Rig::new();
        let (_, _, ended) = r.block(&[Send::Param { time: 0, id: id::PARAPHONY, value: mode }, on(1, 60, 0.8), on(2, 64, 0.8), on(3, 67, 0.8), on(4, 72, 0.8)]);
        assert_eq!(ended.len(), expected_steals, "mode {mode} steal count");
        let (peak, _, _) = r.blocks(4);
        assert!(peak > 0.02);
    }
}

#[test]
fn patchbay_cord_overrides_normalled_vca_over_clap() {
    let mut r = Rig::new();
    // Patch ModWheel (6) -> VcaCvIn (6) with amount 1.0, send CC1 = 110 without note-on.
    let (peak, _, _) = r.block(&[
        Send::Param { time: 0, id: id::PATCH1_SRC, value: 6.0 },
        Send::Param { time: 0, id: id::PATCH1_DST, value: 6.0 },
        Send::Param { time: 0, id: id::PATCH1_AMT, value: 1.0 },
        Send::Midi { time: 0, data: [0xb0, 1, 110] },
    ]);
    assert!(peak > 0.02, "ModWheel -> VcaCvIn patch should drone (peak={peak})");
}

#[test]
fn state_save_and_load_is_deterministic_and_preserves_params() {
    let mut a = Rig::new();
    a.block(&[
        Send::Param { time: 0, id: id::CUTOFF, value: 720.0 },
        Send::Param { time: 0, id: id::FILTER_ROUTING, value: 1.0 },
        Send::Param { time: 0, id: id::DELAY_MODE, value: 1.0 },
        Send::Param { time: 0, id: id::PATCH1_SRC, value: 1.0 },
        Send::Param { time: 0, id: id::PATCH1_DST, value: 1.0 },
        Send::Param { time: 0, id: id::PATCH1_AMT, value: -0.6 },
    ]);
    let s1 = a.h.save().unwrap();
    let s2 = a.h.save().unwrap();
    assert_eq!(s1, s2, "state save must be deterministic");

    let mut b = Rig::new();
    assert!(b.h.load(&s1));
    assert!((b.value(id::CUTOFF) - 720.0).abs() < 1e-3);
    assert!((b.value(id::FILTER_ROUTING) - 1.0).abs() < 1e-3);
    assert!((b.value(id::DELAY_MODE) - 1.0).abs() < 1e-3);
    assert!((b.value(id::PATCH1_AMT) - (-0.6)).abs() < 1e-3);
}

#[test]
fn offers_required_clap_and_oscairn_extensions() {
    let r = Rig::new();
    for name in [c"clap.params", c"clap.state", c"clap.audio-ports", c"clap.note-ports"] {
        // SAFETY: querying extension presence on a live plugin.
        assert!(unsafe { r.h.extension::<u8>(name.to_bytes_with_nul()) }.is_some(), "{name:?}");
    }
    for name in [sys::OSCAIRN_EXT_VOICE_BUDGET.as_slice(), sys::OSCAIRN_EXT_MEMORY] {
        // SAFETY: querying extension presence on a live plugin.
        assert!(unsafe { r.h.extension::<u8>(name) }.is_some());
    }
}

#[test]
fn layout_passes_host_check_and_exposes_every_parameter() {
    let text = std::fs::read_to_string(Path::new(ROOT).join("Layouts/matriarch.json")).unwrap();
    let of = |p: &Param| oscairn_layout::Param { id: p.id, name: p.name.into(), module: p.module.into(), stepped: p.is_stepped(), ..Default::default() };
    let params: Vec<_> = Matriarch::PARAMS.iter().map(of).collect();
    oscairn_layout::check(text.as_bytes(), "matriarch.json", &params).unwrap();

    let layout: Value = serde_json::from_str(&text).unwrap();
    assert!(layout["screen"]["min"]["width"].as_u64() <= Some(640));
    assert!(layout["screen"]["min"]["height"].as_u64() <= Some(340));

    let pages = layout["pages"].as_array().unwrap();
    let titles: Vec<_> = pages.iter().map(|p| p["title"].as_str().unwrap()).collect();
    assert_eq!(
        titles,
        [
            "Arp / Seq",
            "Modulation",
            "Utilities 1",
            "Oscillators",
            "Mixer",
            "Filters",
            "Utilities 2",
            "Envelopes",
            "Stereo Delay",
            "Play / Out",
            "Rear Panel",
            "Patchbay"
        ]
    );
    // The rear panel and the patchbay show jacks again; every other page is a parameter's own.
    let shown = |pages: &[Value]| -> Vec<u32> {
        let elements = pages.iter().flat_map(|p| p["elements"].as_array().unwrap());
        let mut ids: Vec<u32> = elements.filter_map(|e| e["parameter"]["id"].as_u64()).map(|i| i as u32).collect();
        ids.sort_unstable();
        ids
    };
    let slots = id::PATCH1_SRC..=id::PATCH4_AMT;
    let expected: Vec<u32> = Matriarch::PARAMS.iter().map(|p| p.id).collect();
    assert_eq!(shown(&pages[..10]), expected.iter().copied().filter(|i| !slots.contains(i)).collect::<Vec<_>>());
    assert_eq!(shown(&pages[11..]), expected.iter().copied().filter(|&i| slots.contains(&i) || i >= id::JACKS).collect::<Vec<_>>());

    for page in pages {
        let places: Vec<[u64; 4]> =
            page["elements"].as_array().unwrap().iter().map(|e| ["x", "y", "w", "h"].map(|k| e["place"][k].as_u64().unwrap())).collect();
        for (i, a) in places.iter().enumerate() {
            for b in &places[..i] {
                let apart = |k: usize| a[k] + a[k + 2] <= b[k] || b[k] + b[k + 2] <= a[k];
                assert!(apart(0) || apart(1), "{}: {a:?} and {b:?} overlap", page["title"]);
            }
        }
    }
}

/// The jacks' numbers are in saved states: a new jack goes at the end of its list.
#[test]
fn jack_numbers_stay() {
    let name = |id| Matriarch::PARAMS.iter().find(|p| p.id == id).unwrap().name;
    assert_eq!([200, 213, 232, 233, 250, 260].map(name), ["Arp Rate In", "Osc 1 Pitch", "Cutoff 1 In", "Cutoff 2 In", "Amp Trig", "Delay Sync In"]);
    let text = |v: f64| Matriarch::value_to_text(id::JACKS, v).unwrap();
    assert_eq!([0.0, 1.0, 2.0, 24.0, 38.0, 43.0].map(text), ["Normalled", "Dead Patch", "LFO Wave", "Filter Env -", "KB AT", "Main R"]);
}

#[test]
fn a_state_names_a_later_control_only_when_it_is_used() {
    let mut a = Rig::new();
    let plain = a.h.save().unwrap();
    let jack = id::JACKS + JackIn::Cutoff1 as u32;
    let set = |id, value| Send::Param { time: 0, id, value };
    a.block(&[set(jack, 2.0), set(id::ARP_PLAY, 1.0)]);
    let changed = a.h.save().unwrap();
    assert_eq!(changed.len(), plain.len() + 2 * 12, "an id and a value each");
    let mut b = Rig::new();
    assert!(b.h.load(&changed));
    assert_eq!((b.value(jack), b.value(id::ARP_PLAY), b.h.save().unwrap()), (2.0, 1.0, changed));
    // An old state opened over it puts them back.
    assert!(b.h.load(&plain));
    assert_eq!((b.value(jack), b.h.save().unwrap()), (0.0, plain));
}

#[test]
fn a_recorded_sequence_is_in_the_state_and_plays_from_it() {
    let set = |id, value| Send::Param { time: 0, id, value };
    let mut a = Rig::new();
    let plain = a.h.save().unwrap();
    a.block(&[set(id::DELAY_MIX, 0.0), set(id::AMP_RELEASE, 0.01), set(id::ARP_SOURCE, 2.0)]);
    let empty = a.h.save().unwrap();
    a.block(&[on(1, 60, 0.8), on(2, 64, 0.8), on(3, 67, 0.8), on(4, 71, 0.8)]);
    a.block(&[off(1, 60), off(2, 64), off(3, 67), off(4, 71), set(id::SEQ_RATCHET, 1.0), set(id::SEQ_RATCHET, 1.0), set(id::SEQ_TIE, 1.0)]);
    a.block(&[set(id::SEQ_REST, 1.0), on(5, 62, 0.5), off(5, 62)]);
    for button in id::SEQ_REST..=id::TAP_TEMPO {
        assert_eq!(a.value(button), 0.0, "a button goes back by itself");
    }
    // Activated again in the middle of recording, it goes on where it was.
    // SAFETY: CLAP's order of calls on a live plugin, on this thread.
    unsafe {
        let p = a.h.plugin();
        p.stop_processing.unwrap()(p);
        p.deactivate.unwrap()(p);
        assert!(p.activate.unwrap()(p, 48_000.0, 1, FRAMES as u32) && p.start_processing.unwrap()(p));
    }
    a.block(&[on(6, 63, 0.5), off(6, 63)]);
    let saved = a.h.save().unwrap();
    assert_eq!(saved.len(), empty.len() + 3 + 5 * 8);
    assert_eq!(saved[empty.len()..][..11], [1, 5, 0, 4, 0, 3, 102, 60, 64, 67, 71]);
    assert_eq!(saved[empty.len() + 11..], [0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 64, 62, 0, 0, 0, 1, 0, 1, 64, 63, 0, 0, 0]);

    let mut b = Rig::new();
    assert!(b.h.load(&saved));
    assert_eq!(b.h.save().unwrap(), saved);
    let play = [set(id::ARP_SOURCE, 1.0), set(id::ARP_PLAY, 1.0)];
    b.block(&play);
    assert!(b.blocks(400).0 < 1e-4, "nothing plays with no key");
    b.block(&[on(9, 60, 0.8)]);
    let steps: Vec<f32> = (0..4).map(|_| b.blocks(47).0).collect();
    assert!(steps[0] > 0.02 && steps[3] > 0.02, "{steps:?}");
    // A state of a damaged or a later sequence is refused and changes nothing; one without a sequence takes it out.
    let body = empty.len();
    for (at, value) in [(body, 2), (body + 1, 4), (body + 3, 5), (body + 5, 0), (body + 5, 9), (body + 7, 128)] {
        let mut bad = saved.clone();
        bad[at] = value;
        assert!(!b.h.load(&bad), "byte {at}");
    }
    b.block(&[set(id::ARP_SOURCE, 2.0), set(id::ARP_PLAY, 0.0)]);
    assert_eq!(b.h.save().unwrap(), saved);
    assert!(b.h.load(&plain));
    assert_eq!(b.h.save().unwrap(), plain);
}

#[test]
fn tap_tempo_sets_the_rate() {
    let tap = Send::Param { time: 0, id: id::TAP_TEMPO, value: 1.0 };
    let mut r = Rig::new();
    r.block(&[tap]);
    assert_eq!((r.value(id::ARP_RATE), r.value(id::TAP_TEMPO)), (120.0, 0.0));
    for _ in 0..3 {
        // 250 blocks of 128 frames: two thirds of a second.
        assert!(!r.blocks(249).1, "it stays awake to count");
        r.block(&[tap]);
        assert!((r.value(id::ARP_RATE) - 90.0).abs() < 1e-3, "{}", r.value(id::ARP_RATE));
    }
    assert!(r.blocks(1_200).1, "it sleeps when no tap follows");
    assert_eq!(r.h.main_thread(), CLAP_PARAM_RESCAN_VALUES, "the host hears of the new rate");
    let saved = r.h.save().unwrap();
    let mut b = Rig::new();
    assert!(b.h.load(&saved));
    assert!((b.value(id::ARP_RATE) - 90.0).abs() < 1e-3);
}

#[test]
fn sweeps_read_in_hz() {
    let text = |id, v| Matriarch::value_to_text(id, v).unwrap();
    assert_eq!((text(id::UTIL_LFO_RATE, 0.0), text(id::UTIL_LFO_RATE, 1.0)), ("0.07 Hz".into(), "520.00 Hz".into()));
    for id in [id::UTIL_LFO_RATE, id::HPF_CUTOFF] {
        let v = Matriarch::text_to_value(id, &text(id, 0.7)).unwrap();
        assert!((v - 0.7).abs() < 1e-3, "{v}");
        assert!(Matriarch::text_to_value(id, "-3 Hz").is_err() && Matriarch::text_to_value(id, "x").is_err());
    }
}

#[test]
fn jacks_arpeggiator_and_pressure_work_over_clap() {
    let set = |id, value| Send::Param { time: 0, id, value };
    let cable = |to: JackIn, from: JackOut| set(id::JACKS + to as u32, f64::from(from as u8));
    // Pressure opens the VCA of a drone.
    let mut r = Rig::new();
    let (shut, _, _) =
        r.block(&[set(id::DELAY_MIX, 0.0), set(id::VCA_MODE, 2.0), cable(JackIn::Vca1Cv, JackOut::KbAftertouch), cable(JackIn::Vca2Cv, JackOut::KbAftertouch)]);
    let (open, sleeps, _) = r.block(&[Send::Midi { time: 0, data: [0xd0, 127, 0] }]);
    assert!(shut < 1e-6 && open > 0.02 && !sleeps, "{shut} {open}");

    // More notes let go at once than there are voices: the host hears of every one, and of none of the arpeggiator's.
    let mut r = Rig::new();
    let mut events = vec![set(id::ARP_PLAY, 1.0)];
    events.extend((0..16).map(|i| on(i, 40 + i as i16, 0.8)));
    let (peak, _, ended) = r.block(&events);
    assert!(peak > 0.02 && ended.is_empty());
    let (_, _, mut ended) = r.block(&(0..16).map(|i| off(i, 40 + i as i16)).collect::<Vec<_>>());
    ended.extend(r.blocks(2_000).2);
    let mut ids: Vec<i32> = ended.iter().map(|e| e.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, (0..16).collect::<Vec<_>>());
    assert!(r.block(&[]).1, "it sleeps after the last key");
}

/// Every state under `tests/states/<version>/` (each written by that version) opens, saves the same bytes again
/// and sounds. The packages repository's `state-check` plays the same files with the published builds.
#[test]
fn the_saved_states_of_every_release_open_and_sound() {
    let mut count = 0;
    for version in std::fs::read_dir(Path::new(ROOT).join("tests/states")).unwrap() {
        let version = version.unwrap().path();
        if !version.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&version).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_none_or(|e| e != "state") {
                continue;
            }
            let bytes = std::fs::read(&file).unwrap();
            let mut r = Rig::new();
            assert!(r.h.load(&bytes), "{}", file.display());
            assert_eq!(r.h.save().unwrap(), bytes, "{}", file.display());
            r.block(&[on(1, 60, 0.8)]);
            assert!(r.blocks(40).0 > 0.02, "{}", file.display());
            count += 1;
        }
    }
    assert!(count >= 3, "{count} states");
}

/// Writes a release's states: run it on the release's own tag, then `cargo test -p oscairn-matriarch --test plugin
/// write_the_states -- --ignored`.
#[test]
#[ignore = "writes tests/states/<version>/"]
fn write_the_states() {
    let out = Path::new(ROOT).join("tests/states").join(env!("CARGO_PKG_VERSION"));
    std::fs::create_dir_all(&out).unwrap();
    let set = |id, value| Send::Param { time: 0, id, value };
    let cases = [
        ("default.state", vec![]),
        (
            "quad-ping-pong.state",
            vec![set(id::PARAPHONY, 2.0), set(id::DELAY_MODE, 1.0), set(id::DELAY_TIME, 680.0), set(id::DELAY_FEEDBACK, 0.6), set(id::DELAY_MIX, 0.5)],
        ),
        (
            "series-patched.state",
            vec![
                set(id::FILTER_ROUTING, 1.0),
                set(id::RESONANCE_1, 0.5),
                set(id::RESONANCE_2, 0.6),
                set(id::PATCH1_SRC, 1.0),
                set(id::PATCH1_DST, 1.0),
                set(id::PATCH1_AMT, -0.6),
            ],
        ),
    ];
    for (name, events) in cases {
        let mut r = Rig::new();
        r.block(&events);
        std::fs::write(out.join(name), r.h.save().unwrap()).unwrap();
    }
}
