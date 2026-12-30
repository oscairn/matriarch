// SPDX-License-Identifier: AGPL-3.0-or-later
//! The panel's patch jacks. Every input holds the one output patched into it; [`Routing`] is that list worked out for
//! the render loop. Signals are in volts at the levels the Matriarch manual gives. An input's normal (what it carries
//! with no cable) is broken by any cable, a dead patch included.
//!
//! The four attenuverted slots of [`crate::patchbay`] came first and keep their own rules and levels beside these.

macro_rules! jacks {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $v:ident = $label:literal,)* }) => {
        $(#[$doc])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($(#[$vdoc])* $v,)* }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$v,)*];
            pub const COUNT: usize = Self::ALL.len();
            pub const NAMES: [&'static str; Self::COUNT] = [$($label,)*];
        }
    };
}

jacks! {
    /// Output jacks, as an input's choices. Saved by number: add at the end only.
    JackOut {
        /// No cable: the input carries its normal.
        Normalled = "Normalled",
        /// A cable with nothing at its other end: 0 V, and the normal is broken.
        DeadPatch = "Dead Patch",
        LfoWave = "LFO Wave",
        LfoSampleHold = "LFO S&H",
        Noise = "Noise",
        UtilTriangle = "Util LFO Tri",
        UtilSquare = "Util LFO Sq",
        Hpf = "HPF",
        Atten1 = "Atten 1",
        Atten2 = "Atten 2",
        Atten3 = "Atten 3",
        Mult1 = "Mult 1",
        Mult2 = "Mult 2",
        Osc1 = "Osc 1",
        Osc2 = "Osc 2",
        Osc3 = "Osc 3",
        Osc4 = "Osc 4",
        Mix = "Mixer",
        Vcf1 = "VCF 1",
        Vcf2 = "VCF 2",
        Vca1 = "VCA 1",
        Vca2 = "VCA 2",
        VcaSum = "VCA Sum",
        FilterEnv = "Filter Env +",
        FilterEnvInv = "Filter Env -",
        FilterEnvEnd = "Filter Env End",
        AmpEnv = "Amp Env +",
        AmpEnvInv = "Amp Env -",
        AmpEnvEnd = "Amp Env End",
        Delay1 = "Delay 1",
        Delay2 = "Delay 2",
        ArpCv = "Arp CV",
        ArpVel = "Arp Vel",
        ArpGate = "Arp Gate",
        Clock = "Clock",
        KbCv = "KB CV",
        KbGate = "KB Gate",
        KbVel = "KB Vel",
        KbAftertouch = "KB AT",
        PitchWheel = "Pitch Wheel",
        ModWheel = "Mod Wheel",
        ExpPedal = "Exp Pedal",
        MainLeft = "Main L",
        MainRight = "Main R",
    }
}

jacks! {
    /// Input jacks. A jack's place here is its parameter's number: add at the end only.
    JackIn {
        ArpRate = "Arp Rate In",
        ArpClock = "Clock In",
        ArpPlay = "Arp On/Off In",
        ArpReset = "Arp Reset In",
        LfoRate = "LFO Rate In",
        LfoSync = "LFO Sync In",
        /// Normalled to the noise source.
        HpfIn = "HPF In",
        /// Normalled to 8 V, as the other attenuators.
        Atten1In = "Atten 1 In",
        Atten1Cv = "Atten 1 CV",
        Mult1A = "Mult 1 In A",
        Mult1B = "Mult 1 In B",
        Mult1C = "Mult 1 In C",
        UtilRate = "Util Rate In",
        Osc1Pitch = "Osc 1 Pitch",
        /// Normalled to Osc 1's pitch input, and so on down the row.
        Osc2Pitch = "Osc 2 Pitch",
        Osc3Pitch = "Osc 3 Pitch",
        Osc4Pitch = "Osc 4 Pitch",
        Osc1Fm = "Osc 1 Lin FM",
        Osc2Fm = "Osc 2 Lin FM",
        Osc3Fm = "Osc 3 Lin FM",
        Osc4Fm = "Osc 4 Lin FM",
        Osc1Pwm = "Osc 1 PWM",
        Osc2Pwm = "Osc 2 PWM",
        Osc3Pwm = "Osc 3 PWM",
        Osc4Pwm = "Osc 4 PWM",
        /// Normalled to its oscillator.
        MixOsc1 = "Mix Osc 1 In",
        MixOsc2 = "Mix Osc 2 In",
        MixOsc3 = "Mix Osc 3 In",
        MixOsc4 = "Mix Osc 4 In",
        MixNoise = "Mix Noise In",
        /// Normalled to the mixer.
        Vcf1In = "VCF 1 In",
        /// Normalled to the mixer, or to VCF 1 in series.
        Vcf2In = "VCF 2 In",
        Cutoff1 = "Cutoff 1 In",
        /// Normalled to Cutoff 1.
        Cutoff2 = "Cutoff 2 In",
        Spacing = "Spacing In",
        EnvAmount = "Env Amt In",
        Atten2In = "Atten 2 In",
        Atten2Cv = "Atten 2 CV",
        Atten3In = "Atten 3 In",
        Atten3Cv = "Atten 3 CV",
        Mult2A = "Mult 2 In A",
        Mult2B = "Mult 2 In B",
        Mult2C = "Mult 2 In C",
        /// Normalled to the filters, as the filter mode says.
        Vca1In = "VCA 1 In",
        Vca2In = "VCA 2 In",
        /// Normalled to 8 V, full level.
        Vca1Cv = "VCA 1 CV",
        Vca2Cv = "VCA 2 CV",
        /// Normalled to the keyboard's gate, as the three after it; a cable in either jack of an envelope breaks it.
        FilterGate = "Filter Gate",
        FilterTrig = "Filter Trig",
        AmpGate = "Amp Gate",
        AmpTrig = "Amp Trig",
        /// Normalled to its VCA.
        Delay1In = "Delay 1 In",
        Delay2In = "Delay 2 In",
        DelayTime = "Delay Time",
        /// Normalled to Delay Time.
        DelayTime1 = "Delay Time 1",
        DelayTime2 = "Delay Time 2",
        DelayFeedback = "Delay FB",
        /// Normalled to Delay FB.
        DelayFeedback2 = "Delay FB 2",
        DelayMix = "Delay Mix In",
        DelayPingPong = "Ping-Pong In",
        /// Normalled to the arpeggiator's clock.
        DelaySync = "Delay Sync In",
    }
}

impl JackOut {
    #[inline]
    pub fn from_value(v: f32) -> Self {
        Self::ALL.get((v + 0.5) as usize).copied().unwrap_or(Self::Normalled)
    }
}

/// The cables: which output each input jack holds.
pub type Cables = [JackOut; JackIn::COUNT];

/// The cables as the render loop reads them, worked out when they change.
#[derive(Clone, Copy, Debug)]
pub struct Routing {
    cables: Cables,
    /// One bit per output with a cable in it.
    used: u64,
}

impl Routing {
    pub fn new(cables: Cables) -> Self {
        let used = cables.iter().fold(0, |bits, &out| bits | 1 << out as u32) & !1;
        Self { cables, used }
    }

    #[inline(always)]
    pub fn source(&self, input: JackIn) -> JackOut {
        self.cables[input as usize]
    }

    #[inline(always)]
    pub fn patched(&self, input: JackIn) -> bool {
        self.source(input) != JackOut::Normalled
    }

    #[inline(always)]
    pub fn uses(&self, out: JackOut) -> bool {
        self.used & 1 << out as u32 != 0
    }
}

/// What each output jack carries now, in volts. One read before it is written in a sample holds the last sample's.
#[derive(Clone, Copy, Debug)]
pub struct Volts([f32; JackOut::COUNT]);

/// The rails: nothing leaves a jack past them, so a feedback patch stays finite.
const RAIL: f32 = 12.0;

impl Volts {
    pub const ZERO: Self = Self([0.0; JackOut::COUNT]);

    #[inline(always)]
    pub fn get(&self, out: JackOut) -> f32 {
        self.0[out as usize]
    }

    #[inline(always)]
    pub fn set(&mut self, out: JackOut, volts: f32) {
        self.0[out as usize] = if volts.is_finite() { volts.clamp(-RAIL, RAIL) } else { 0.0 };
    }
}

/// An attenuator (Utilities): the knob and its CV (8 V for the whole of it) add up to the gain, -1 to 1.
#[inline(always)]
pub fn attenuate(input: f32, knob: f32, cv: f32) -> f32 {
    input * (knob + cv / 8.0).clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attenuator_inverts_and_multiplies() {
        assert_eq!(attenuate(3.0, 1.0, 0.0), 3.0);
        assert_eq!(attenuate(3.0, -1.0, 0.0), -3.0);
        assert_eq!(attenuate(3.0, 0.0, 0.0), 0.0);
        // At noon it is a ring modulator: both signs of both inputs.
        for (a, b, y) in [(4.0, 4.0, 2.0), (-4.0, 4.0, -2.0), (4.0, -4.0, -2.0), (-4.0, -4.0, 2.0)] {
            assert_eq!(attenuate(a, 0.0, b), y);
        }
        assert_eq!(attenuate(5.0, 0.5, 8.0), 5.0, "the gain stops at the knob's end");
    }

    #[test]
    fn routing_lists_the_cables() {
        let mut cables = [JackOut::Normalled; JackIn::COUNT];
        cables[JackIn::Cutoff2 as usize] = JackOut::DeadPatch;
        cables[JackIn::Osc1Pitch as usize] = JackOut::LfoWave;
        let r = Routing::new(cables);
        assert!(r.patched(JackIn::Cutoff2) && r.patched(JackIn::Osc1Pitch) && !r.patched(JackIn::Cutoff1));
        assert!(r.uses(JackOut::LfoWave) && !r.uses(JackOut::Atten1) && !r.uses(JackOut::Normalled));
        for (i, &out) in JackOut::ALL.iter().enumerate() {
            assert_eq!(JackOut::from_value(i as f32), out);
        }
    }
}
