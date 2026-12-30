// SPDX-License-Identifier: AGPL-3.0-or-later
//! The arpeggiator, the sequencer's playback and their clock, which also times the staircase LFO wave, the synced
//! delay and the Clock output.

use crate::engine::Note;
use crate::params::ArpMode;
use crate::seq::{Step, STEP_NOTES};
use va_dsp::rng::xorshift;

/// Keys an arpeggio holds; one more replaces the oldest.
pub const ARP_KEYS: usize = 16;

#[derive(Clone, Copy, Debug)]
struct Key {
    /// The host's note, until its key is let go.
    note: Option<Note>,
    key: i16,
    velocity: f32,
}

/// How the clock and pattern run in one sample.
#[derive(Clone, Copy, Debug)]
pub struct ArpControl {
    pub running: bool,
    /// Steps a sample, before swing.
    pub steps: f32,
    /// Where the second step of each pair starts: 1 (even) to 1.5.
    pub swing: f32,
    /// How much of a step sounds, 0 to 1.
    pub gate: f32,
    pub mode: ArpMode,
    pub octaves: usize,
    /// The Clock input's state when it has a cable: each rise is a step.
    pub clock_in: Option<bool>,
    pub reset: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ArpTick {
    pub clock: bool,
    /// The sounding step ends (before `step` starts).
    pub off: bool,
    pub step: Option<Hit>,
}

/// The notes a step starts: one of an arpeggio's, up to four of a sequence's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hit {
    keys: [i16; STEP_NOTES],
    count: usize,
    pub velocity: f32,
    /// They go on from the notes that sound, with no new envelope.
    pub tie: bool,
}

impl Hit {
    pub fn keys(&self) -> &[i16] {
        &self.keys[..self.count]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Arp {
    /// In the order they were played.
    keys: [Option<Key>; ARP_KEYS],
    len: usize,
    /// Steps played since the pattern started.
    count: usize,
    restart: bool,
    /// Place in a pair of steps, 0 to 2.
    pos: f32,
    clock_was: bool,
    reset_was: bool,
    since_clock: f32,
    /// The current step's length in samples.
    period: f32,
    since_step: f32,
    sounding: bool,
    /// The step's notes, how many times they play in it, and how many times they have.
    hit: Hit,
    hits: u8,
    played: u8,
    /// The next step is tied to this one, so its notes sound to its end.
    into_tie: bool,
    /// The random direction's next sequence step, drawn a step early to know of its tie.
    drawn: u32,
    rng: u32,
}

impl Arp {
    pub const fn new() -> Self {
        Self {
            keys: [None; ARP_KEYS],
            len: 0,
            count: 0,
            restart: false,
            pos: 0.0,
            clock_was: false,
            reset_was: false,
            since_clock: 0.0,
            period: 6_000.0,
            since_step: 1e9,
            sounding: false,
            hit: Hit { keys: [0; STEP_NOTES], count: 0, velocity: 0.0, tie: false },
            hits: 1,
            played: 1,
            into_tie: false,
            drawn: 0,
            rng: 0x4152_5031,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn any_down(&self) -> bool {
        self.keys.iter().flatten().any(|k| k.note.is_some())
    }

    /// The current step's length in samples.
    pub fn period(&self) -> f32 {
        self.period
    }

    /// The Clock output: high for the first half of each step.
    #[inline]
    pub fn clock_high(&self) -> bool {
        self.since_step < 0.5 * self.period
    }

    /// Takes out the keys `out` picks, telling `on_end` of the host's notes among them.
    fn remove(&mut self, out: impl Fn(&Key) -> bool, on_end: &mut impl FnMut(Note)) {
        let mut kept = 0;
        for i in 0..self.len {
            let Some(k) = self.keys[i].take() else { continue };
            if out(&k) {
                k.note.into_iter().for_each(&mut *on_end);
            } else {
                self.keys[kept] = Some(k);
                kept += 1;
            }
        }
        self.len = kept;
    }

    /// A key joins the pattern; the first after every key was let go starts a new one. A sequence that Hold or the
    /// pedal kept playing (`sequence`) goes on in the new key.
    pub fn press(&mut self, note: Note, velocity: f32, sequence: bool, on_end: &mut impl FnMut(Note)) {
        if !self.any_down() {
            self.restart |= !(sequence && self.len > 0);
            self.remove(|_| true, on_end);
        }
        self.remove(|k| k.key == note.key, on_end);
        if self.len == ARP_KEYS {
            let oldest = self.keys[0].map(|k| k.key);
            self.remove(|k| Some(k.key) == oldest, on_end);
        }
        self.keys[self.len] = Some(Key { note: Some(note), key: note.key, velocity });
        self.len += 1;
    }

    /// Keys are let go; with `keep` (Hold, or the pedal) they stay in the pattern.
    pub fn release(&mut self, filter: Note, keep: bool, on_end: &mut impl FnMut(Note)) {
        if keep {
            for k in self.keys.iter_mut().flatten() {
                if k.note.is_some_and(|n| n.matches(filter)) {
                    k.note.take().into_iter().for_each(&mut *on_end);
                }
            }
        } else {
            self.remove(|k| k.note.is_some_and(|n| n.matches(filter)), on_end);
        }
    }

    /// Keys kept after they were let go leave the pattern.
    pub fn drop_kept(&mut self) {
        self.remove(|k| k.note.is_none(), &mut |_| {});
    }

    /// The `n`th step's key: the pattern as played, then again an octave higher for each octave.
    fn at(&self, n: usize, octaves: usize) -> Option<Hit> {
        let k = self.keys[n % self.len]?;
        let octave = (n / self.len).min(octaves) as i16;
        Some(Hit { keys: [(k.key + 12 * octave).min(127), 0, 0, 0], count: 1, velocity: k.velocity, tie: false })
    }

    /// A step's notes, moved so that the sequence's first note is the last key played.
    fn transposed(&self, step: &Step, sequence: &[Step]) -> Hit {
        let root = sequence.iter().find_map(|s| s.keys().first());
        let key = self.keys[..self.len].iter().flatten().last();
        let shift = key.zip(root).map_or(0, |(k, &r)| k.key - i16::from(r));
        Hit {
            keys: step.keys.map(|k| i16::from(k) + shift),
            count: step.keys().len(),
            velocity: f32::from(step.velocity) / 127.0,
            tie: step.tie && self.sounding,
        }
    }

    /// One sample. With `sequence` its steps play while a key is in the pattern, else the pattern's keys do.
    pub fn tick(&mut self, c: &ArpControl, sequence: Option<&[Step]>) -> ArpTick {
        let mut t = ArpTick::default();
        self.since_step += 1.0;
        match c.clock_in {
            Some(high) => {
                self.since_clock += 1.0;
                if high && !self.clock_was {
                    t.clock = true;
                    self.period = self.since_clock;
                    self.since_clock = 0.0;
                }
                self.clock_was = high;
            }
            None => {
                let steps = if c.steps.is_finite() { c.steps.clamp(1e-9, 1.0) } else { 1e-9 };
                let was = self.pos;
                self.pos += steps;
                let first = self.pos >= 2.0 || (self.restart && c.running);
                if first {
                    self.pos = if self.restart { 0.0 } else { self.pos % 2.0 };
                }
                t.clock = first || (was < c.swing && self.pos >= c.swing);
                if t.clock {
                    self.period = if first { c.swing } else { 2.0 - c.swing } / steps;
                }
            }
        }
        if t.clock {
            self.since_step = 0.0;
        }
        // A reset takes the pattern to its first step, which repeats for as long as the input is high.
        if core::mem::take(&mut self.restart) || (c.reset && (!self.reset_was || t.clock)) {
            self.count = 0;
        }
        self.reset_was = c.reset;

        let steps = sequence.map_or(self.len * c.octaves, <[Step]>::len);
        let plays = c.running && self.len > 0 && steps > 0;
        let sub = self.period / f32::from(self.hits);
        let again = plays && !t.clock && self.played < self.hits && self.since_step >= f32::from(self.played) * sub;
        let mut tied = false;
        if plays && t.clock {
            let place = |count: usize| match c.mode {
                // The last note of each way is the first of the way back, as the manual says.
                ArpMode::ForwardBackward => {
                    let n = count % (2 * steps);
                    n.min(2 * steps - 1 - n)
                }
                _ => count % steps,
            };
            let mut n = place(self.count);
            self.count = self.count.wrapping_add(1);
            let mut next = place(self.count);
            if c.mode == ArpMode::Random {
                if sequence.is_some() {
                    n = self.drawn as usize % steps;
                }
                self.drawn = xorshift(&mut self.rng);
                next = self.drawn as usize % steps;
                if sequence.is_none() {
                    n = next;
                }
            }
            (self.hits, self.played, self.into_tie) = (1, 1, false);
            if let Some(sequence) = sequence {
                let step = &sequence[n];
                tied = step.tie && self.sounding;
                self.hits = step.ratchet;
                self.into_tie = sequence[next].tie;
                self.hit = self.transposed(step, sequence);
            } else {
                self.hit = self.at(n, c.octaves).unwrap_or_default();
            }
        }
        let gate_ends = |a: &Self| !(a.into_tie && a.played == a.hits) && a.since_step >= (f32::from(a.played - 1) + c.gate) * sub;
        if self.sounding && (!plays || again || if t.clock { !tied } else { gate_ends(self) }) {
            self.sounding = false;
            t.off = true;
        }
        if again {
            self.played += 1;
            self.hit.tie = false;
        }
        if plays && (t.clock || again) && self.hit.count > 0 {
            t.step = Some(self.hit);
            self.sounding = true;
        }
        t
    }
}

impl Default for Arp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const STEP: f32 = 1.0 / 100.0;

    fn control() -> ArpControl {
        ArpControl { running: true, steps: STEP, swing: 1.0, gate: 0.5, mode: ArpMode::Order, octaves: 1, clock_in: None, reset: false }
    }

    fn note(key: i16) -> Note {
        Note { id: i32::from(key), port: 0, channel: 0, key }
    }

    fn arp(keys: &[i16]) -> Arp {
        let mut a = Arp::new();
        for &k in keys {
            a.press(note(k), 0.8, false, &mut |_| {});
        }
        a
    }

    /// Each step's sample and key.
    fn steps(a: &mut Arp, c: &ArpControl, samples: usize) -> Vec<(usize, i16)> {
        (0..samples).filter_map(|i| a.tick(c, None).step.map(|h| (i, h.keys()[0]))).collect()
    }

    fn keys(a: &mut Arp, c: &ArpControl, n: usize) -> Vec<i16> {
        steps(a, c, n * 100 + 50).iter().map(|s| s.1).take(n).collect()
    }

    #[test]
    fn patterns() {
        assert_eq!(keys(&mut arp(&[64, 60, 67]), &control(), 7), [64, 60, 67, 64, 60, 67, 64], "the order played");
        let two = ArpControl { octaves: 2, ..control() };
        assert_eq!(keys(&mut arp(&[60, 67]), &two, 5), [60, 67, 72, 79, 60]);
        let back = ArpControl { mode: ArpMode::ForwardBackward, ..control() };
        assert_eq!(keys(&mut arp(&[60, 64, 67]), &back, 8), [60, 64, 67, 67, 64, 60, 60, 64], "the ends play twice");
        let random = ArpControl { mode: ArpMode::Random, octaves: 4, ..control() };
        let played = keys(&mut arp(&[60, 64]), &random, 200);
        for k in [60, 64, 72, 76, 84, 88, 96, 100] {
            assert!(played.contains(&k), "{k}");
        }
        assert_eq!(played.iter().filter(|k| ![0, 4].contains(&(*k % 12))).count(), 0);
    }

    #[test]
    fn swing_and_gate_length() {
        let c = ArpControl { swing: 1.5, gate: 0.25, ..control() };
        let mut a = arp(&[60]);
        let (mut on, mut off) = (Vec::new(), Vec::new());
        for i in 0..400i32 {
            let t = a.tick(&c, None);
            if t.step.is_some() {
                on.push(i);
            }
            if t.off {
                off.push(i);
            }
        }
        for (got, want) in on.iter().zip([0, 150, 200, 350]).chain(off.iter().zip([38, 163, 238, 363])) {
            assert!((got - want).abs() <= 2, "{on:?} {off:?}");
        }
        assert_eq!((on.len(), off.len()), (4, 4));
    }

    #[test]
    fn hold_keeps_the_pattern_until_a_new_one() {
        let mut ended = Vec::new();
        let mut a = arp(&[60, 64]);
        a.release(note(60), true, &mut |n| ended.push(n.key));
        a.press(note(67), 0.8, false, &mut |_| {});
        assert_eq!(keys(&mut a, &control(), 3), [60, 64, 67], "a key still down: the new one is added");
        a.release(Note::NONE, true, &mut |n| ended.push(n.key));
        assert_eq!(ended, [60, 64, 67], "the host hears of each once");
        assert!(!a.any_down() && !a.is_empty());
        a.press(note(72), 0.8, false, &mut |_| {});
        assert_eq!(keys(&mut a, &control(), 2), [72, 72], "every key was up: a new pattern");
        a.release(note(72), false, &mut |_| {});
        assert!(a.is_empty());
        assert_eq!(steps(&mut a, &control(), 500), []);
    }

    #[test]
    fn more_keys_than_fit_replace_the_oldest() {
        let mut a = arp(&(40..56).collect::<Vec<_>>());
        let mut ended = Vec::new();
        a.press(note(80), 0.8, false, &mut |n| ended.push(n.key));
        assert_eq!((ended, a.len), (std::vec![40], ARP_KEYS));
    }

    #[test]
    fn clock_input_steps_and_reset_returns() {
        let mut a = arp(&[60, 64, 67]);
        let mut played = Vec::new();
        for i in 0..700 {
            let c = ArpControl { clock_in: Some(i % 70 < 10), reset: (200..220).contains(&i), ..control() };
            if let Some(h) = a.tick(&c, None).step {
                played.push((i, h.keys()[0]));
            }
        }
        assert_eq!(played[..5], [(0, 60), (70, 64), (140, 67), (210, 60), (280, 64)]);
        let mut a = arp(&[60, 64, 67]);
        assert_eq!(keys(&mut a, &ArpControl { reset: true, ..control() }, 3), [60; 3]);
    }
    /// Notes, tie and ratchet of each step.
    fn sequence(steps: &[(&[u8], bool, u8)]) -> Vec<Step> {
        let step = |&(notes, tie, ratchet): &(&[u8], bool, u8)| {
            let mut s = Step { count: notes.len() as u8, velocity: 100, tie, ratchet, ..Step::REST };
            s.keys[..notes.len()].copy_from_slice(notes);
            s
        };
        steps.iter().map(step).collect()
    }

    /// A note-on's sample, keys and tie.
    type On = (i32, Vec<i16>, bool);

    /// Each note-on, and each note-off's sample.
    fn play(a: &mut Arp, c: &ArpControl, seq: &[Step], samples: i32) -> (Vec<On>, Vec<i32>) {
        let (mut on, mut off) = (Vec::new(), Vec::new());
        for i in 0..samples {
            let t = a.tick(c, Some(seq));
            if t.off {
                off.push(i);
            }
            if let Some(h) = t.step {
                on.push((i, h.keys().to_vec(), h.tie));
            }
        }
        (on, off)
    }

    fn near(got: &[i32], want: &[i32]) {
        assert!(got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g - w).abs() <= 2), "{got:?}, {want:?} wanted");
    }

    #[test]
    fn a_sequence_plays_chords_rests_ties_and_ratchets() {
        let seq = sequence(&[(&[60, 64, 67, 71], false, 1), (&[], true, 1), (&[], false, 1), (&[62], false, 4), (&[65], true, 1)]);
        let (on, off) = play(&mut arp(&[60]), &control(), &seq, 490);
        near(&on.iter().map(|o| o.0).collect::<Vec<_>>(), &[0, 300, 325, 350, 375, 400]);
        assert_eq!(on[0].1, [60, 64, 67, 71]);
        assert!(on[1..5].iter().all(|o| o.1 == [62] && !o.2));
        assert_eq!((&on[5].1, on[5].2), (&std::vec![65], true), "tied notes come with no gap");
        // The chord sounds through the tie; the last ratchet through to the note tied to it.
        near(&off, &[150, 312, 337, 362, 450]);
        // With the gate all the way open each ratchet still ends before the next.
        let (on, off) = play(&mut arp(&[60]), &ArpControl { gate: 1.0, ..control() }, &sequence(&[(&[60], false, 4)]), 190);
        near(&on.iter().map(|o| o.0).collect::<Vec<_>>(), &[0, 25, 50, 75, 100, 125, 150, 175]);
        near(&off, &[25, 50, 75, 100, 125, 150, 175]);
        // Swing moves the second step, and its ratchets with it.
        let (on, _) = play(&mut arp(&[60]), &ArpControl { swing: 1.5, ..control() }, &sequence(&[(&[60], false, 2)]), 199);
        near(&on.iter().map(|o| o.0).collect::<Vec<_>>(), &[0, 75, 150, 175]);
    }

    #[test]
    fn a_tie_with_nothing_before_it_holds_nothing() {
        let (on, off) = play(&mut arp(&[60]), &control(), &sequence(&[(&[], false, 1), (&[], true, 1), (&[60], true, 1)]), 290);
        assert_eq!((on.len(), on[0].2), (1, false), "a new envelope");
        near(&off, &[250]);
        assert_eq!(play(&mut arp(&[60]), &control(), &[], 500), (std::vec![], std::vec![]), "an empty sequence is silent");
        assert_eq!(play(&mut Arp::new(), &control(), &sequence(&[(&[60], false, 1)]), 500), (std::vec![], std::vec![]), "no key, no sequence");
    }

    #[test]
    fn sequence_directions() {
        let seq = sequence(&[(&[60], false, 1), (&[64], false, 1), (&[67], false, 1)]);
        let keys = |mode, octaves, n| -> Vec<i16> {
            let c = ArpControl { mode, octaves, ..control() };
            play(&mut arp(&[60]), &c, &seq, n * 100 - 50).0.iter().map(|o| o.1[0]).collect()
        };
        assert_eq!(keys(ArpMode::Order, 3, 7), [60, 64, 67, 60, 64, 67, 60], "the octaves are the arpeggiator's");
        assert_eq!(keys(ArpMode::ForwardBackward, 1, 8), [60, 64, 67, 67, 64, 60, 60, 64]);
        let random = keys(ArpMode::Random, 1, 200);
        for k in [60, 64, 67] {
            assert!((40..100).contains(&random.iter().filter(|&&r| r == k).count()), "{k}: {random:?}");
        }
        assert_ne!(random[..9], keys(ArpMode::Order, 1, 9));
        // A tie holds the step drawn before it, whichever that is.
        let tied = sequence(&[(&[60], false, 1), (&[], true, 1)]);
        let c = ArpControl { mode: ArpMode::Random, ..control() };
        let (_, off) = play(&mut arp(&[60]), &c, &tied, 20_000);
        assert!(off.iter().all(|i| (48..=52).contains(&(i % 100))), "a note ended at a tie: {off:?}");
        assert!(off.windows(2).any(|w| w[1] - w[0] > 150), "no step was held");
    }

    #[test]
    fn a_sequence_moves_to_the_last_key_while_it_plays() {
        let seq = sequence(&[(&[], false, 1), (&[60, 64], false, 1), (&[67], false, 1)]);
        let mut a = arp(&[60]);
        let next = |a: &mut Arp| play(a, &control(), &seq, 100).0.into_iter().map(|o| o.1).collect::<Vec<_>>();
        assert_eq!((next(&mut a), next(&mut a)), (std::vec![], std::vec![std::vec![60, 64]]), "its first note is the key");
        a.press(note(65), 0.8, true, &mut |_| {});
        assert_eq!(next(&mut a), [[72]]);
        a.release(note(65), false, &mut |_| {});
        next(&mut a);
        assert_eq!(next(&mut a), [[60, 64]], "the key still down has it back");
        a.release(note(60), true, &mut |_| {});
        a.press(note(48), 0.8, true, &mut |_| {});
        assert_eq!(next(&mut a), [[55]], "held, it goes on from where it is");
        a.release(note(48), false, &mut |_| {});
        a.press(note(62), 0.8, true, &mut |_| {});
        assert_eq!((next(&mut a), next(&mut a)), (std::vec![], std::vec![std::vec![62, 66]]), "stopped, it starts over");
    }

    #[test]
    fn high_rate_steps_do_not_wedge_clock() {
        let mut a = arp(&[60]);
        let fast = ArpControl { steps: 5.0, ..control() };
        for _ in 0..1000 {
            a.tick(&fast, None);
        }
        let slow = ArpControl { steps: 0.01, ..control() };
        let mut clocks = 0;
        for _ in 0..50 {
            if a.tick(&slow, None).clock {
                clocks += 1;
            }
        }
        assert!(clocks <= 1, "clock wedged after high-rate burst: {clocks} clocks in 50 samples");

        let nan = ArpControl { steps: f32::NAN, ..control() };
        let zero = ArpControl { steps: 0.0, ..control() };
        a.tick(&nan, None);
        a.tick(&zero, None);
        assert!(a.pos.is_finite() && a.pos >= 0.0 && a.pos < 2.0, "non-finite/unwrapped pos: {}", a.pos);
    }
}
