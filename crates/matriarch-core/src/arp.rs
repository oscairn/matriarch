// SPDX-License-Identifier: AGPL-3.0-or-later
//! The arpeggiator and its clock, which also times the staircase LFO wave, the synced delay and the Clock output.

use crate::engine::Note;
use crate::params::ArpMode;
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
    /// A step's key and velocity.
    pub step: Option<(i16, f32)>,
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

    /// A key joins the pattern; the first after every key was let go starts a new one.
    pub fn press(&mut self, note: Note, velocity: f32, on_end: &mut impl FnMut(Note)) {
        if !self.any_down() {
            self.remove(|_| true, on_end);
            self.restart = true;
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
    fn at(&self, n: usize, octaves: usize) -> Option<(i16, f32)> {
        let k = self.keys[n % self.len]?;
        let octave = (n / self.len).min(octaves) as i16;
        Some(((k.key + 12 * octave).min(127), k.velocity))
    }

    pub fn tick(&mut self, c: &ArpControl) -> ArpTick {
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
                let was = self.pos;
                self.pos += c.steps;
                let first = self.pos >= 2.0 || (self.restart && c.running);
                if first {
                    self.pos = if self.restart { 0.0 } else { self.pos - 2.0 };
                }
                t.clock = first || (was < c.swing && self.pos >= c.swing);
                if t.clock {
                    self.period = if first { c.swing } else { 2.0 - c.swing } / c.steps;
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

        let plays = c.running && self.len > 0;
        if self.sounding && (!plays || t.clock || self.since_step >= c.gate * self.period) {
            self.sounding = false;
            t.off = true;
        }
        if plays && t.clock {
            let steps = self.len * c.octaves;
            let n = match c.mode {
                ArpMode::Order => self.count % steps,
                // The last note of each way is the first of the way back, as the manual says.
                ArpMode::ForwardBackward => {
                    let n = self.count % (2 * steps);
                    n.min(2 * steps - 1 - n)
                }
                ArpMode::Random => xorshift(&mut self.rng) as usize % steps,
            };
            self.count = self.count.wrapping_add(1);
            t.step = self.at(n, c.octaves);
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
            a.press(note(k), 0.8, &mut |_| {});
        }
        a
    }

    /// Each step's sample and key.
    fn steps(a: &mut Arp, c: &ArpControl, samples: usize) -> Vec<(usize, i16)> {
        (0..samples).filter_map(|i| a.tick(c).step.map(|(k, _)| (i, k))).collect()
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
            let t = a.tick(&c);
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
        a.press(note(67), 0.8, &mut |_| {});
        assert_eq!(keys(&mut a, &control(), 3), [60, 64, 67], "a key still down: the new one is added");
        a.release(Note::NONE, true, &mut |n| ended.push(n.key));
        assert_eq!(ended, [60, 64, 67], "the host hears of each once");
        assert!(!a.any_down() && !a.is_empty());
        a.press(note(72), 0.8, &mut |_| {});
        assert_eq!(keys(&mut a, &control(), 2), [72, 72], "every key was up: a new pattern");
        a.release(note(72), false, &mut |_| {});
        assert!(a.is_empty());
        assert_eq!(steps(&mut a, &control(), 500), []);
    }

    #[test]
    fn more_keys_than_fit_replace_the_oldest() {
        let mut a = arp(&(40..56).collect::<Vec<_>>());
        let mut ended = Vec::new();
        a.press(note(80), 0.8, &mut |n| ended.push(n.key));
        assert_eq!((ended, a.len), (std::vec![40], ARP_KEYS));
    }

    #[test]
    fn clock_input_steps_and_reset_returns() {
        let mut a = arp(&[60, 64, 67]);
        let mut played = Vec::new();
        for i in 0..700 {
            let c = ArpControl { clock_in: Some(i % 70 < 10), reset: (200..220).contains(&i), ..control() };
            if let Some((k, _)) = a.tick(&c).step {
                played.push((i, k));
            }
        }
        assert_eq!(played[..5], [(0, 60), (70, 64), (140, 67), (210, 60), (280, 64)]);
        let mut a = arp(&[60, 64, 67]);
        assert_eq!(keys(&mut a, &ArpControl { reset: true, ..control() }, 3), [60; 3]);
    }
}
