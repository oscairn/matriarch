// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration tests for `oscairn-matriarch` through its `clap_entry`, verifying zero audio-thread
//! allocations, paraphony, dual ladder filter modes, patchbay overrides, BBD delay, state round-trip,
//! `oscairn.voice-budget`, and `Layouts/matriarch.json` validation.

use oscairn_matriarch::{clap_entry, id, Matriarch};
use oscairn_plugin::clap_sys::ext::params::{clap_plugin_params, CLAP_EXT_PARAMS};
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
fn layout_passes_host_check_and_exposes_every_parameter_once() {
    let text = std::fs::read_to_string(Path::new(ROOT).join("Layouts/matriarch.json")).unwrap();
    let of = |p: &Param| oscairn_layout::Param { id: p.id, name: p.name.into(), module: p.module.into(), stepped: p.is_stepped(), ..Default::default() };
    let params: Vec<_> = Matriarch::PARAMS.iter().map(of).collect();
    oscairn_layout::check(text.as_bytes(), "matriarch.json", &params).unwrap();

    let layout: Value = serde_json::from_str(&text).unwrap();
    assert!(layout["screen"]["min"]["width"].as_u64() <= Some(640));
    assert!(layout["screen"]["min"]["height"].as_u64() <= Some(340));

    let elements: Vec<&Value> = layout["pages"].as_array().unwrap().iter().flat_map(|p| p["elements"].as_array().unwrap()).collect();
    let mut shown: Vec<u64> = elements.iter().filter_map(|e| e["parameter"]["id"].as_u64()).collect();
    shown.sort_unstable();
    let mut expected: Vec<u64> = Matriarch::PARAMS.iter().map(|p| u64::from(p.id)).collect();
    expected.sort_unstable();
    assert_eq!(shown, expected, "every parameter must appear once in Layouts/matriarch.json");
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
