// SPDX-License-Identifier: AGPL-3.0-or-later
//! The step sequencer's memory and its recorder, and the Tap button's tempo. [`crate::arp`] plays the steps.

/// Steps a sequence holds.
pub const SEQ_STEPS: usize = 256;
/// Notes a step holds.
pub const STEP_NOTES: usize = 4;
/// The most times a step plays its notes (the manual's "up to eight Ratchets").
pub const MAX_RATCHET: u8 = 8;

/// One step. With no notes it is a rest, or with `tie` it holds the notes before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// In the order they were played; the first `count` are used.
    pub keys: [u8; STEP_NOTES],
    pub count: u8,
    /// `0..=127`.
    pub velocity: u8,
    /// The step goes on from the one before it without a new envelope.
    pub tie: bool,
    /// How many times the notes play in the step, `1..=MAX_RATCHET`.
    pub ratchet: u8,
}

impl Step {
    pub const REST: Self = Self { keys: [0; STEP_NOTES], count: 0, velocity: 0, tie: false, ratchet: 1 };
    pub const TIE: Self = Self { tie: true, ..Self::REST };

    pub fn keys(&self) -> &[u8] {
        &self.keys[..usize::from(self.count).min(STEP_NOTES)]
    }

    fn valid(&self) -> bool {
        usize::from(self.count) <= STEP_NOTES
            && self.keys().iter().all(|&k| k < 128)
            && self.velocity < 128
            && (1..=MAX_RATCHET).contains(&self.ratchet)
            && (self.count > 0 || self.ratchet == 1)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sequence {
    steps: [Step; SEQ_STEPS],
    len: usize,
}

impl Sequence {
    pub const fn new() -> Self {
        Self { steps: [Step::REST; SEQ_STEPS], len: 0 }
    }

    pub fn steps(&self) -> &[Step] {
        &self.steps[..self.len]
    }

    /// Adds a step at the end. False, and no change, when the sequence is full or the step is not one it can hold.
    pub fn push(&mut self, step: Step) -> bool {
        let fits = self.len < SEQ_STEPS && step.valid();
        if fits {
            self.steps[self.len] = step;
            self.len += 1;
        }
        fits
    }

    fn last(&mut self) -> Option<&mut Step> {
        self.steps[..self.len].last_mut()
    }
}

impl Default for Sequence {
    fn default() -> Self {
        Self::new()
    }
}

/// The sequence, and where its recording stands.
#[derive(Clone, Copy, Debug)]
pub struct Sequencer {
    pub sequence: Sequence,
    /// The keys down since the last step began, a bit each: another key joins their step.
    down: u128,
    /// Record was just turned on: the next note or rest starts a new sequence, as on the hardware.
    fresh: bool,
}

impl Sequencer {
    pub const fn new(sequence: Sequence) -> Self {
        Self { sequence, down: 0, fresh: true }
    }

    /// Record is turned on.
    pub fn arm(&mut self) {
        self.down = 0;
        self.fresh = true;
    }

    fn begin(&mut self, step: Step) {
        if core::mem::take(&mut self.fresh) {
            self.sequence.len = 0;
        }
        self.sequence.push(step);
    }

    /// A key makes a step, or joins the chord still held up to `notes`. With one note a step (the mono voice mode), a
    /// key played over another is a step tied to it.
    pub fn press(&mut self, key: i16, velocity: f32, notes: usize) {
        let Some(key) = u8::try_from(key).ok().filter(|&k| k < 128) else { return };
        let velocity = (velocity * 127.0 + 0.5) as u8;
        let over = self.down != 0;
        self.down |= 1 << key;
        if !over || notes == 1 {
            self.begin(Step { keys: [key, 0, 0, 0], count: 1, velocity: velocity.min(127), tie: over, ratchet: 1 });
        } else if let Some(s) = self.sequence.last() {
            let n = usize::from(s.count);
            if n < notes.min(STEP_NOTES) && !s.keys().contains(&key) {
                s.keys[n] = key;
                s.count += 1;
                s.velocity = velocity.min(127);
            }
        }
    }

    /// A key is let go; every key when it is negative.
    pub fn release(&mut self, key: i16) {
        match u8::try_from(key) {
            Ok(k) if k < 128 => self.down &= !(1 << k),
            _ => self.down = 0,
        }
    }

    pub fn rest(&mut self) {
        self.begin(Step::REST);
        self.down = 0;
    }

    /// Adds a step that holds the one before it.
    pub fn tie(&mut self) {
        if !self.fresh && self.sequence.len > 0 {
            self.sequence.push(Step::TIE);
            self.down = 0;
        }
    }

    /// Adds a ratchet to the last step entered.
    pub fn ratchet(&mut self) {
        if !self.fresh {
            if let Some(s) = self.sequence.last().filter(|s| s.count > 0) {
                s.ratchet = (s.ratchet + 1).min(MAX_RATCHET);
            }
        }
    }

    pub fn clear(&mut self) {
        self.sequence.len = 0;
        self.down = 0;
    }
}

impl Default for Sequencer {
    fn default() -> Self {
        Self::new(Sequence::new())
    }
}

/// The tempo range of the hardware's Rate knob.
pub const TEMPO_MIN: f32 = 20.0;
pub const TEMPO_MAX: f32 = 280.0;
/// A tap later than this after the last starts a new count. It is the slowest tempo's beat.
const TAP_TIMEOUT_S: f32 = 3.0;

/// The tempo of the last four taps.
#[derive(Clone, Copy, Debug, Default)]
pub struct TapTempo {
    /// Samples since the last tap, while they count.
    since: Option<u32>,
    intervals: [u32; 3],
    /// Intervals since the first tap.
    count: usize,
}

impl TapTempo {
    /// Whether another tap would count with the last.
    pub fn waiting(&self) -> bool {
        self.since.is_some()
    }

    pub fn advance(&mut self, samples: usize, sample_rate: f32) {
        if let Some(since) = &mut self.since {
            *since = since.saturating_add(samples as u32);
            if *since as f32 > TAP_TIMEOUT_S * sample_rate {
                *self = Self::default();
            }
        }
    }

    /// The tempo in BPM, from the second tap on.
    pub fn tap(&mut self, sample_rate: f32) -> Option<f32> {
        let since = self.since.replace(0)?;
        self.intervals[self.count % self.intervals.len()] = since;
        self.count += 1;
        let n = self.count.min(self.intervals.len());
        let mean = self.intervals[..n].iter().sum::<u32>() as f32 / n as f32;
        Some((60.0 * sample_rate / mean.max(1.0)).clamp(TEMPO_MIN, TEMPO_MAX))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn recorded(s: &Sequencer) -> Vec<(Vec<u8>, bool, u8)> {
        s.sequence.steps().iter().map(|s| (s.keys().to_vec(), s.tie, s.ratchet)).collect()
    }

    #[test]
    fn recording_enters_chords_rests_ties_and_ratchets() {
        let mut s = Sequencer::default();
        s.arm();
        s.tie();
        s.ratchet();
        assert!(s.sequence.steps().is_empty(), "nothing to tie or ratchet yet");
        for key in [60, 64, 67, 67, 71, 74] {
            s.press(key, 1.0, 4);
        }
        s.release(-1);
        s.ratchet();
        s.rest();
        s.ratchet();
        s.press(62, 0.5, 4);
        s.tie();
        s.press(65, 0.25, 4);
        let want =
            [(std::vec![60, 64, 67, 71], false, 2), (std::vec![], false, 1), (std::vec![62], false, 1), (std::vec![], true, 1), (std::vec![65], false, 1)];
        assert_eq!(recorded(&s), want, "a rest or a tie ends the step before it, keys down or not");
        assert_eq!([0, 2, 4].map(|i| s.sequence.steps()[i].velocity), [127, 64, 32]);
        for _ in 0..20 {
            s.ratchet();
        }
        assert_eq!(s.sequence.steps()[4].ratchet, MAX_RATCHET);

        // Armed again, the old sequence stays until a note or a rest replaces it.
        s.arm();
        s.tie();
        assert_eq!(s.sequence.steps().len(), 5);
        s.press(48, 1.0, 4);
        assert_eq!(recorded(&s), [(std::vec![48], false, 1)]);
        s.clear();
        assert!(s.sequence.steps().is_empty());
    }

    #[test]
    fn the_voice_mode_limits_a_step_and_mono_ties_overlapping_keys() {
        let mut s = Sequencer::default();
        s.arm();
        for key in [60, 64, 67] {
            s.press(key, 1.0, 2);
        }
        assert_eq!(recorded(&s), [(std::vec![60, 64], false, 1)]);
        s.arm();
        s.press(60, 1.0, 1);
        s.press(62, 1.0, 1);
        s.release(60);
        s.release(62);
        s.press(64, 1.0, 1);
        assert_eq!(recorded(&s), [(std::vec![60], false, 1), (std::vec![62], true, 1), (std::vec![64], false, 1)]);
    }

    #[test]
    fn a_full_sequence_takes_no_more() {
        let mut s = Sequencer::default();
        s.arm();
        for i in 0..SEQ_STEPS as i16 + 10 {
            s.press(i % 100, 1.0, 4);
            s.release(-1);
        }
        assert_eq!(s.sequence.steps().len(), SEQ_STEPS);
        assert_eq!(s.sequence.steps()[SEQ_STEPS - 1].keys(), [55]);
        let mut q = Sequence::new();
        let note = Step { count: 1, ..Step::REST };
        for bad in [Step { count: 5, ..note }, Step { keys: [128, 0, 0, 0], ..note }, Step { ratchet: 0, ..note }, Step { ratchet: 9, ..note }] {
            assert!(!q.push(bad), "{bad:?}");
        }
        assert!(q.push(note));
    }

    #[test]
    fn tap_tempo_averages_four_taps_and_forgets_after_three_seconds() {
        const SR: f32 = 48_000.0;
        let mut t = TapTempo::default();
        let tap = |t: &mut TapTempo, after: usize| {
            t.advance(after, SR);
            t.tap(SR)
        };
        assert_eq!(tap(&mut t, 0), None, "one tap has no tempo");
        assert_eq!(tap(&mut t, 24_000), Some(120.0));
        assert_eq!(tap(&mut t, 48_000), Some(80.0), "the mean of two");
        assert_eq!(tap(&mut t, 24_000), Some(90.0), "of three");
        assert_eq!(tap(&mut t, 24_000), Some(90.0), "the first interval is out");
        assert_eq!(tap(&mut t, 24_000), Some(120.0));
        assert_eq!(tap(&mut t, 144_001), None, "too late: a new count");
        assert_eq!(tap(&mut t, 144_000), Some(TEMPO_MIN));
        t.advance(144_001, SR);
        assert!(!t.waiting());
        tap(&mut t, 0);
        assert_eq!(tap(&mut t, 10), Some(TEMPO_MAX));
        assert_eq!(tap(&mut t, 0), Some(TEMPO_MAX));
    }
}
