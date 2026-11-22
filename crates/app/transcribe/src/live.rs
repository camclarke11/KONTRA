//! Practice by ear: the keys a player strikes heard as they play, through
//! a microphone, for a keyboard with no MIDI cable.
//!
//! The same model that transcribes a recording listens ([`crate::Model`]),
//! run on the signal's last half second every few hundredths of one, and
//! only as far as it tells keys struck (its onsets, and the velocities
//! they lean on; not its offsets, frames or pedal), which is a third of
//! its work. A key struck shows near the window's end about a twentieth
//! of a second after it sounds.
//!
//! [`Ear`] hears keys; [`Listener`] is what practice makes of them: the
//! keys the song waits for that the player struck, a chord taken as played
//! when most of it was heard, the song's own notes (heard back from the
//! loudspeakers) left out, and keys struck that were not wanted.
//!
//! `examples/ear.rs` scores it against a recording of a song being played.
//! On 2026-11-23, on songs rendered through sampled pianos (The Grandeur,
//! and Noire as the song's own sound from a loudspeaker), with a room's
//! echo and hiss added: of a study's and a pop arrangement's chords, 92 to
//! 100 in 100 were heard, half of them within 30 to 50 ms; of a dense
//! concert arrangement's, 78 to 92. A hand's chords were taken as played
//! from the loudspeaker's sound alone 0 to 1 time in 100, and for the key
//! a semitone, a fifth or an octave away 1 to 4 times in 100 (more in the
//! dense one). A piano no louder than the room's hiss is not heard.

use std::path::Path;

use tract_onnx::prelude::*;

use crate::{KEYS, RATE};

/// A set of keys, a bit each.
pub type Keys = u128;

fn bit(key: u8) -> Keys {
    1 << (key & 127)
}

/// Samples of the signal the model is run on: 0.48 s.
const WINDOW: usize = 7680;

/// Samples between runs: 0.04 s.
const HOP: usize = 640;

/// Samples a frame of the model's output.
const FRAME: usize = 160;

/// The frames at the window's end looked in for keys struck: a key is
/// heard as soon as it shows, and for this long after if it only then
/// becomes wanted (a chord played a little ahead of the song).
const TAIL: usize = 20;

/// A key the song waits for is struck when its onset is over this,
const WANTED: f32 = 0.25;

/// or over this, with another key of its chord struck surely in the same
/// moment: a chord's lower and inner keys are the fainter;
const WITH: f32 = 0.12;

/// or, struck again while it still rings from the last time, over this
/// (a ringing string is heard struck now and then);
const AGAIN: f32 = 0.4;

/// and any other key, which is only shown as wrong, over this: lower, the
/// model hears a key nobody struck every few seconds, and a wrong key
/// shown to a player who played none is worse than one missed.
const OTHER: f32 = 0.8;

/// Seconds between two strikes of a key, at least: nearer is one strike,
/// seen again.
const APART: f64 = 0.08;

/// The first key the model hears: A0.
const LOWEST: u8 = 21;

/// To the model's rate from any other, as the signal comes: each sample
/// out a windowed sinc over the samples in about it, cut off under the
/// lower rate's Nyquist.
struct Resampler {
    /// Samples in to a sample out.
    step: f64,
    /// The cutoff, as a share of the rate in.
    cut: f64,
    /// Samples in either side of a sample out that are weighed.
    reach: f64,
    /// The samples in not yet done with, and where the next sample out
    /// falls among them.
    held: Vec<f32>,
    at: f64,
}

/// Zero crossings of the sinc either side.
const CROSSINGS: f64 = 12.0;

impl Resampler {
    fn new(from: f64) -> Self {
        let step = from / f64::from(RATE);
        let cut = 0.92 * (1.0 / step).min(1.0);
        let reach = CROSSINGS / cut;
        Self {
            step,
            cut,
            reach,
            held: Vec::with_capacity(8192),
            at: reach,
        }
    }

    /// `samples` in; each sample out to `out`.
    fn feed(&mut self, samples: &[f32], out: &mut impl FnMut(f32)) {
        self.held.extend_from_slice(samples);
        while self.at + self.reach < self.held.len() as f64 {
            let first = (self.at - self.reach).ceil().max(0.0) as usize;
            let last = (self.at + self.reach).floor() as usize;
            let mut sum = 0.0f64;
            for (n, &x) in (self.held.iter().enumerate())
                .skip(first)
                .take(last + 1 - first)
            {
                let d = n as f64 - self.at;
                let t = std::f64::consts::PI * self.cut * d;
                let sinc = if t.abs() < 1e-9 { 1.0 } else { t.sin() / t };
                let window = 0.5 + 0.5 * (std::f64::consts::PI * d / self.reach).cos();
                sum += f64::from(x) * sinc * window;
            }
            out((sum * self.cut) as f32);
            self.at += self.step;
        }
        // What no sample out reaches back to any more goes.
        let done = (self.at - self.reach).floor().max(0.0) as usize;
        if done > 4096 {
            self.held.drain(..done);
            self.at -= done as f64;
        }
    }
}

/// A key heard struck.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strike {
    pub key: u8,
    /// When, in seconds of the signal heard.
    pub at: f64,
    /// How sure the model is, 0 to 1.
    pub sure: f32,
}

/// Hears the keys struck in a signal as it comes.
pub struct Ear {
    plan: std::sync::Arc<TypedSimplePlan>,
    resampler: Resampler,
    /// The signal's last [`WINDOW`] samples at the model's rate.
    recent: Vec<f32>,
    /// Samples since the model last ran, and heard in all.
    fresh: usize,
    heard: u64,
    /// The loudest sample since the level was last asked for.
    peak: f32,
}

impl Ear {
    /// An ear for a signal of `rate` samples a second, with the
    /// transcription model at `model` ([`crate::model_path`]).
    ///
    /// # Errors
    /// When the model cannot be read or is not that model.
    pub fn load(model: &Path, rate: f64) -> Result<Self, String> {
        let fail = |e: TractError| format!("{}: {e}", model.display());
        let mut graph = tract_onnx::onnx()
            .model_for_path(model)
            .and_then(|m| m.with_input_fact(0, f32::fact([1, WINDOW]).into()))
            .map_err(fail)?;
        // Only its first output, the onsets: the rest of the graph that
        // they do not need is left out.
        let onsets = graph.output_outlets().map_err(fail)?.first().copied();
        let onsets = onsets.ok_or_else(|| format!("{}: no outputs", model.display()))?;
        graph.select_output_outlets(&[onsets]).map_err(fail)?;
        let plan = graph
            .into_optimized()
            .and_then(|m| m.into_runnable())
            .map_err(fail)?;
        Ok(Self {
            plan,
            resampler: Resampler::new(rate.max(1000.0)),
            recent: vec![0.0; WINDOW],
            fresh: 0,
            heard: 0,
            peak: 0.0,
        })
    }

    /// The loudest sample since this was last asked, 0 to 1: what a meter
    /// shows.
    pub fn level(&mut self) -> f32 {
        std::mem::take(&mut self.peak)
    }

    /// Seconds of the signal heard.
    #[must_use]
    pub fn now(&self) -> f64 {
        self.heard as f64 / f64::from(RATE)
    }

    /// Hears `samples`, the signal's next, one channel. Each key whose
    /// onset shows in the last [`TAIL`] frames over `sure` (which says how
    /// sure each key must be) is told to `struck`, each time the model
    /// runs: the same strike is told again while it is in them.
    ///
    /// The model runs on the calling thread, about a fiftieth of a second
    /// each [`HOP`]: not one for the audio thread.
    ///
    /// # Errors
    /// When the model fails.
    pub fn hear(
        &mut self,
        samples: &[f32],
        sure: &impl Fn(u8) -> f32,
        struck: &mut impl FnMut(Strike),
    ) -> Result<(), String> {
        let (recent, fresh, heard, peak) = (
            &mut self.recent,
            &mut self.fresh,
            &mut self.heard,
            &mut self.peak,
        );
        let mut due = false;
        self.resampler.feed(samples, &mut |x| {
            let x = if x.is_finite() { x } else { 0.0 };
            recent.push(x);
            *peak = peak.max(x.abs());
            *fresh += 1;
            *heard += 1;
            due |= *fresh >= HOP;
        });
        let over = self.recent.len().saturating_sub(WINDOW);
        self.recent.drain(..over);
        if !due {
            return Ok(());
        }
        self.fresh = 0;
        // As loud as it comes: turned up, a quiet signal is heard an
        // octave off far more often, and no more of it is heard.
        let x = tract_ndarray::Array2::from_shape_vec((1, WINDOW), self.recent.clone())
            .map_err(|e| e.to_string())?;
        let out = (self.plan)
            .run(tvec!(Tensor::from(x).into()))
            .map_err(|e| e.to_string())?;
        let onsets = out.first().ok_or("the model gave nothing")?;
        let onsets = onsets
            .to_plain_array_view::<f32>()
            .map_err(|e| e.to_string())?;
        let onsets = onsets
            .as_slice()
            .ok_or("the model's onsets are not in a row")?;
        let frames = onsets.len() / KEYS;
        let now = self.now();
        for key in 0..KEYS {
            // Its surest frame of the last few, the later of two as sure.
            let column = onsets.iter().skip(key).step_by(KEYS).enumerate();
            let best = column
                .skip(frames.saturating_sub(TAIL))
                .max_by(|a, b| a.1.total_cmp(b.1));
            let Some((frame, &value)) = best else {
                continue;
            };
            let key = LOWEST + key as u8;
            if value >= sure(key) {
                // The window's last frame is now.
                let ago = (frames - 1 - frame) * FRAME;
                struck(Strike {
                    key,
                    at: now - ago as f64 / f64::from(RATE),
                    sure: value,
                });
            }
        }
        Ok(())
    }
}

/// How many keys of a chord of `n` must be heard for it to be taken as
/// played: all of one or two, and three in five of more (two of three,
/// three of four or five, four of six). A microphone misses a key of a
/// full chord now and then, an inner one mostly, and a song that then
/// stood still would be worse than one a little forgiving.
fn enough(n: u32) -> u32 {
    if n <= 2 { n } else { (n * 3).div_ceil(5) }
}

/// Seconds the song's own note may be heard back for after it sounds:
/// through the loudspeakers, the room, the microphone and the model.
const ECHO: f64 = 0.5;

/// Seconds a key rings on after it is struck, as far as striking it again
/// goes ([`AGAIN`]), and as far as hearing it as a wrong key goes.
const RINGS: f64 = 1.5;
const LINGERS: f64 = 4.0;

/// Seconds a key not wanted stands before it is told as wrong.
const STOOD: f64 = 0.1;

/// Semitones between keys that share partials: octaves, and the twelfth.
const SHARED: [u8; 4] = [12, 19, 24, 36];

/// Seconds apart, at most, two keys' strikes are the same moment.
const SAME: f64 = 0.07;

/// Seconds the keys of a chord may be heard apart and still be most of
/// the chord together.
const TOGETHER: f64 = 0.4;

/// What the [`Listener`] heard in the samples it was given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// Keys the song waits for, struck.
    pub struck: Keys,
    /// Keys struck that it does not wait for.
    pub wrong: Keys,
}

/// What practice makes of what the [`Ear`] hears.
pub struct Listener {
    ear: Ear,
    /// When each key was last told as struck for the song, and as wrong:
    /// a strike is told once.
    told: [f64; 128],
    flagged: [f64; 128],
    /// When the song itself last played each key.
    sung: [f64; 128],
    /// Whether most of a chord heard is the chord ([`enough`]); it is,
    /// unless a test says not.
    pub forgiving: bool,
}

impl Listener {
    /// A listener to a signal of `rate` samples a second, with the model
    /// at `model`.
    ///
    /// # Errors
    /// When the model cannot be read.
    pub fn load(model: &Path, rate: f64) -> Result<Self, String> {
        Ok(Self {
            ear: Ear::load(model, rate)?,
            told: [f64::NEG_INFINITY; 128],
            flagged: [f64::NEG_INFINITY; 128],
            sung: [f64::NEG_INFINITY; 128],
            forgiving: true,
        })
    }

    /// The loudest sample since this was last asked, 0 to 1.
    pub fn level(&mut self) -> f32 {
        self.ear.level()
    }

    /// The song itself just played `keys` aloud: heard back, they are not
    /// the player's.
    pub fn sang(&mut self, keys: Keys) {
        let now = self.ear.now();
        for (key, at) in self.sung.iter_mut().enumerate() {
            if keys & bit(key as u8) != 0 {
                *at = now;
            }
        }
    }

    /// Whether `strike` is the shadow of another key's: one an octave or
    /// more from it (a key whose partials it shares) was struck in the
    /// same moment by the player, for the song (and is not wanted with it
    /// now, as a chord's octave is). The model hears a note's first
    /// hundredths of a second an octave off now and then.
    fn shadow(&self, strike: &Strike, want: Keys) -> bool {
        SHARED.iter().any(|&apart| {
            [strike.key.checked_sub(apart), strike.key.checked_add(apart)]
                .into_iter()
                .flatten()
                .filter(|&other| other < 128 && want & bit(other) == 0)
                .filter_map(|other| self.told.get(usize::from(other)))
                .any(|&told| (strike.at - told).abs() < SAME)
        })
    }

    /// Hears `samples`, the microphone's next. The song waits for the
    /// keys in `want`, of which those in `have` are struck already.
    ///
    /// # Errors
    /// When the model fails.
    pub fn hear(&mut self, samples: &[f32], want: Keys, have: Keys) -> Result<Heard, String> {
        let mut strikes = [None::<Strike>; 128];
        let sure = |key: u8| if want & bit(key) != 0 { WITH } else { OTHER };
        self.ear.hear(samples, &sure, &mut |s| {
            if let Some(slot) = strikes.get_mut(usize::from(s.key)) {
                *slot = Some(s);
            }
        })?;
        let now = self.ear.now();
        let mut heard = Heard::default();
        for s in strikes.iter().flatten() {
            let k = usize::from(s.key);
            // The song's own, heard back.
            if self
                .sung
                .get(k)
                .is_some_and(|&at| s.at < at + ECHO && s.at > at - APART)
            {
                continue;
            }
            // The same strike, seen again.
            let seen = |told: &[f64; 128]| told.get(k).is_some_and(|&at| s.at <= at + APART);
            // How long ago the key was last struck, as far as was told.
            let since = |told: &[f64; 128]| told.get(k).map_or(f64::INFINITY, |&at| s.at - at);
            if want & bit(s.key) != 0 {
                // Nor a key just taken for the chord before, heard an
                // octave off as its strike began; nor one still ringing,
                // unless it is surely struck again.
                let ringing = since(&self.told) < RINGS && s.sure < AGAIN;
                // A faint one, only beside a sure one of its chord.
                let alone = s.sure < WANTED
                    && !strikes.iter().flatten().any(|o| {
                        o.key != s.key
                            && want & bit(o.key) != 0
                            && o.sure >= WANTED
                            && (o.at - s.at).abs() < SAME
                    });
                if seen(&self.told) || ringing || alone || self.shadow(s, want) {
                    continue;
                }
                heard.struck |= bit(s.key);
            } else {
                // A key not wanted is wrong only once it has stood a
                // while: it may be the next chord's, played a little
                // early, or the start of a strike misheard. A key lately
                // struck is its string ringing on.
                let lingers = since(&self.told).min(since(&self.flagged)) < LINGERS;
                // Nor is any key, while the song's own notes are in the
                // air: heard back through a loudspeaker they are heard
                // as other keys too often.
                let aloud = self
                    .sung
                    .iter()
                    .any(|&at| s.at < at + ECHO && s.at > at - APART);
                if now - s.at < STOOD || lingers || aloud || self.shadow(s, 0) {
                    continue;
                }
                heard.wrong |= bit(s.key);
            }
            for told in [&mut self.told, &mut self.flagged] {
                if let Some(at) = told.get_mut(k) {
                    *at = s.at;
                }
            }
        }
        // Most of a chord heard together is the chord.
        let n = want.count_ones();
        if self.forgiving && n >= 3 && heard.struck != 0 {
            let chord = (have | heard.struck) & want;
            let lately = (0..128u8)
                .filter(|&k| {
                    let at = self.told.get(usize::from(k)).copied();
                    chord & bit(k) != 0 && at.is_some_and(|at| at > now - TOGETHER)
                })
                .count();
            if lately as u32 >= enough(n) {
                heard.struck |= want & !have;
            }
        }
        Ok(heard)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn a_tone_keeps_its_pitch_and_level_from_any_rate() {
        for from in [44_100.0, 48_000.0, 96_000.0, 16_000.0, 22_050.0] {
            let mut r = Resampler::new(from);
            let tone: Vec<f32> = (0..(from as usize))
                .map(|n| (std::f64::consts::TAU * 1000.0 * n as f64 / from).sin() as f32)
                .collect();
            let mut out = Vec::new();
            for block in tone.chunks(480) {
                r.feed(block, &mut |x| out.push(x));
            }
            // A second in, a second out (but the reach at either end).
            assert!(
                (15_900..=16_000).contains(&out.len()),
                "{} from {from}",
                out.len()
            );
            // 1 kHz at 16 kHz: 16 samples a period, as loud as it was.
            let body = &out[4000..12_000];
            let peak = body.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!((0.97..1.03).contains(&peak), "peak {peak} from {from}");
            let crossings = body
                .windows(2)
                .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
                .count();
            assert_eq!(crossings, 500, "from {from}");
        }
    }

    #[test]
    fn a_tone_over_the_models_reach_is_not_heard() {
        let mut r = Resampler::new(48_000.0);
        let tone: Vec<f32> = (0..48_000)
            .map(|n| (std::f64::consts::TAU * 11_000.0 * f64::from(n) / 48_000.0).sin() as f32)
            .collect();
        let mut out = Vec::new();
        r.feed(&tone, &mut |x| out.push(x));
        let peak = out[2000..].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak < 0.01, "peak {peak}");
    }

    #[test]
    fn most_of_a_chord_is_enough() {
        assert_eq!([1, 2, 3, 4, 5, 6, 8].map(enough), [1, 2, 2, 3, 3, 4, 5]);
    }
}
