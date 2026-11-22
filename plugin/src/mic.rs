//! Practice by ear: the microphone hears the keys the player strikes on a
//! keyboard that has no MIDI cable, and practice ([`crate::practice`])
//! takes them as it takes a MIDI keyboard's.
//!
//! The player turns it on beside "Practice"; it then listens only while
//! they practise (a hand is chosen), and the microphone is closed the rest
//! of the time. A thread of its own owns the microphone, as the system
//! gives it (its default input, at its own rate), and runs the listener
//! ([`kontra_transcribe::live`]: the transcription model, on the signal's
//! last half second) on what it hears; the audio thread only says which
//! notes the song itself plays, so that they are not taken for the
//! player's when the microphone hears them back.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_queue::ArrayQueue;
use kontra_transcribe::live::{Keys, Listener};
use kontra_ui::practice::Listening;

use crate::lock;
use crate::practice::Practice;

/// How long a key the microphone heard stays down for practice: struck
/// keys are let go at once, wrong ones shown this long.
const SHOWN: Duration = Duration::from_millis(350);

/// A microphone that gives nothing but zeros this long is one the system
/// keeps from the app.
const DEAF: Duration = Duration::from_secs(3);

/// The steps its level is shown in: the editor draws a frame a step.
const STEPS: f32 = 12.0;

const CLOSED: u8 = 0;
const OPENING: u8 = 1;
const HEARING: u8 = 2;
const FAILED: u8 = 3;

/// What the thread and the editor share.
#[derive(Default)]
struct State {
    stage: AtomicU8,
    /// Its level, in [`STEPS`].
    level: AtomicU32,
    problem: Mutex<Option<String>>,
    /// Moves whenever what is shown changes.
    revision: AtomicU32,
    seen: AtomicU32,
}

impl State {
    fn set(&self, stage: u8, problem: Option<String>) {
        self.stage.store(stage, Ordering::Relaxed);
        *lock(&self.problem) = problem;
        self.level.store(0, Ordering::Relaxed);
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn level(&self, level: f32) {
        let steps = (level.clamp(0.0, 1.0).sqrt() * STEPS).round() as u32;
        if self.level.swap(steps, Ordering::Relaxed) != steps {
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

/// The thread that listens, and how to stop it.
struct Worker {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// The microphone, shared by the editor and the tick.
#[derive(Default)]
pub struct Mic {
    /// The player's switch.
    on: AtomicBool,
    state: Arc<State>,
    worker: Mutex<Option<Worker>>,
}

impl Mic {
    /// The player turned practice by ear on or off.
    pub fn switch(&self, on: bool) {
        if self.on.swap(on, Ordering::Relaxed) != on {
            self.state.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// On the tick: listens while it is switched on and the player
    /// practises (`practising`), and closes the microphone when not.
    pub fn update(&self, practising: bool, practice: &Arc<Practice>) {
        let wanted = practising && self.on.load(Ordering::Relaxed);
        let mut worker = lock(&self.worker);
        // One that failed is not tried again until it is asked for anew.
        if worker.as_ref().is_some_and(|w| w.thread.is_finished()) && !wanted {
            *worker = None;
        }
        match (wanted, worker.is_some()) {
            (true, false) => {
                self.state.set(OPENING, None);
                let stop = Arc::new(AtomicBool::new(false));
                let (theirs, state, practice) = (
                    Arc::clone(&stop),
                    Arc::clone(&self.state),
                    Arc::clone(practice),
                );
                let thread =
                    std::thread::Builder::new()
                        .name("kontra-mic".into())
                        .spawn(move || {
                            let ended = listen(&theirs, &state, &practice);
                            practice.listen(false);
                            match ended {
                                Ok(()) => state.set(CLOSED, None),
                                Err(e) => state.set(FAILED, Some(e)),
                            }
                        });
                match thread {
                    Ok(thread) => *worker = Some(Worker { stop, thread }),
                    Err(e) => self
                        .state
                        .set(FAILED, Some(format!("it did not start: {e}"))),
                }
            }
            (false, true) => {
                if let Some(w) = worker.take() {
                    w.stop.store(true, Ordering::Relaxed);
                    let _ = w.thread.join();
                }
                self.state.set(CLOSED, None);
            }
            _ => {}
        }
    }

    /// What the editor shows.
    pub fn shown(&self) -> Listening {
        let stage = self.state.stage.load(Ordering::Relaxed);
        Listening {
            on: self.on.load(Ordering::Relaxed),
            hearing: stage == HEARING,
            level: (self.state.level.load(Ordering::Relaxed) as f32 / STEPS).powi(2),
            problem: lock(&self.state.problem).clone(),
        }
    }

    /// Whether what is shown moved since the editor last asked.
    pub fn changed(&self) -> bool {
        let now = self.state.revision.load(Ordering::Acquire);
        self.state.seen.swap(now, Ordering::AcqRel) != now
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        if let Some(w) = lock(&self.worker).take() {
            w.stop.store(true, Ordering::Relaxed);
            let _ = w.thread.join();
        }
    }
}

fn keys(set: Keys) -> impl Iterator<Item = u8> {
    (0..128u8).filter(move |&k| set & (1 << k) != 0)
}

/// The default microphone's stream, one channel (its channels' mean) into
/// `queue`, and its rate.
fn open(queue: &Arc<ArrayQueue<f32>>) -> Result<(cpal::Stream, f64), String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("no microphone was found")?;
    let config = device
        .default_input_config()
        .map_err(|e| format!("the microphone cannot be opened ({e})"))?;
    let rate = f64::from(config.sample_rate());
    let channels = usize::from(config.channels()).max(1);
    let format = config.sample_format();
    let config: cpal::StreamConfig = config.into();
    // Its frames, each channel scaled to -1..1 by `unit`, as one channel.
    fn feed<T: Copy>(
        queue: &ArrayQueue<f32>,
        data: &[T],
        channels: usize,
        unit: impl Fn(T) -> f32,
    ) {
        for frame in data.chunks(channels) {
            let sum: f32 = frame.iter().map(|&x| unit(x)).sum();
            let _ = queue.force_push(sum / channels as f32);
        }
    }
    let failed = |e: cpal::StreamError| eprintln!("microphone: {e}");
    let q = Arc::clone(queue);
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _: &_| feed(&q, data, channels, |x| x),
            failed,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            &config,
            move |data: &[i16], _: &_| feed(&q, data, channels, |x| f32::from(x) / 32_768.0),
            failed,
            None,
        ),
        cpal::SampleFormat::U16 => device.build_input_stream(
            &config,
            move |data: &[u16], _: &_| {
                feed(&q, data, channels, |x| (f32::from(x) - 32_768.0) / 32_768.0)
            },
            failed,
            None,
        ),
        cpal::SampleFormat::I32 => device.build_input_stream(
            &config,
            move |data: &[i32], _: &_| feed(&q, data, channels, |x| x as f32 / 2_147_483_648.0),
            failed,
            None,
        ),
        other => {
            return Err(format!(
                "the microphone's samples ({other}) are not ones KONTRA reads"
            ));
        }
    }
    .map_err(|e| format!("the microphone cannot be opened ({e})"))?;
    stream
        .play()
        .map_err(|e| format!("the microphone did not start ({e})"))?;
    Ok((stream, rate))
}

/// Listens until `stop`: what the microphone hears, through the listener,
/// into `practice`.
fn listen(stop: &AtomicBool, state: &State, practice: &Practice) -> Result<(), String> {
    let model = kontra_transcribe::model_path().ok_or(
        "it needs the transcription model, piano-transcription.onnx, which is not installed \
         (see tools/transcribe-model)",
    )?;
    // Two seconds of room: the model is read while the microphone runs.
    let queue = Arc::new(ArrayQueue::new(192_000));
    let (stream, rate) = open(&queue)?;
    let listener = Listener::load(&model, rate)?;
    while queue.pop().is_some() {}
    let heard = hear(stop, state, practice, &queue, listener);
    drop(stream);
    heard
}

/// Until `stop`: the signal in `queue` through `listener` into `practice`,
/// the keys it hears struck as presses, and its level into `state`.
fn hear(
    stop: &AtomicBool,
    state: &State,
    practice: &Practice,
    queue: &ArrayQueue<f32>,
    mut listener: Listener,
) -> Result<(), String> {
    practice.listen(true);
    state.set(HEARING, None);
    let mut block = Vec::with_capacity(8192);
    // Keys down for practice, and when each is let go.
    let mut down: Vec<(Instant, u8)> = Vec::new();
    // A microphone the system keeps from the app gives zeros: how long
    // nothing but silence has come, until anything else does.
    let mut silent = Some(Instant::now());
    let mut deaf = false;
    while !stop.load(Ordering::Relaxed) {
        block.clear();
        block.extend(std::iter::from_fn(|| queue.pop()).take(8192));
        let now = Instant::now();
        down.retain(|&(until, key)| {
            let held = now < until;
            if !held {
                practice.press(key, false);
            }
            held
        });
        if block.is_empty() {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        let sung = practice.sung();
        if sung != 0 {
            listener.sang(sung);
        }
        let (want, have) = practice.wanted();
        let heard = listener.hear(&block, want, have)?;
        for key in keys(heard.struck) {
            practice.press(key, true);
            practice.press(key, false);
        }
        for key in keys(heard.wrong) {
            practice.press(key, true);
            down.push((now + SHOWN, key));
        }
        let level = listener.level();
        if level > 0.0 {
            silent = None;
            if std::mem::take(&mut deaf) {
                state.set(HEARING, None);
            }
        } else if !deaf && silent.is_some_and(|since| now - since > DEAF) {
            deaf = true;
            let why = "the microphone gives no sound: allow KONTRA to use it in \
                       System Settings › Privacy & Security › Microphone, then turn this on again";
            state.set(HEARING, Some(why.into()));
        }
        state.level(level);
    }
    for (_, key) in down {
        practice.press(key, false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontra_ui::practice::Hands;

    const RATE: f64 = 48_000.0;

    /// The whole of practice by ear but the microphone itself: a recording
    /// of a song being played (both hands, in time) comes in as the
    /// microphone's signal would, as fast as it was played, while the song
    /// plays in practice mode; the song waits for each chord, hears it,
    /// and so keeps up with the recording to its end.
    ///
    /// It needs the model and a recording with its MIDI file: set
    /// `KONTRA_TRANSCRIBE_MODEL`, `KONTRA_EAR_AUDIO` and `KONTRA_EAR_MIDI`
    /// to run it (it is skipped otherwise), and takes as long as the
    /// recording.
    #[test]
    fn a_song_practised_by_ear_keeps_up_with_its_player() {
        let var = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
        let (Some(model), Some(audio), Some(midi)) = (
            kontra_transcribe::model_path(),
            var("KONTRA_EAR_AUDIO"),
            var("KONTRA_EAR_MIDI"),
        ) else {
            return;
        };
        let [l, r] = kontra_transcribe::audio::read_stereo(&audio, RATE as u32).unwrap();
        let signal: Vec<f32> = l.iter().zip(&r).map(|(a, b)| (a + b) * 0.5).collect();
        let songs = crate::song::Songs::default();
        songs.practice.set_hands(Hands::Both);
        songs
            .open_at(&midi, &kontra_library::Touch::NONE, None)
            .unwrap();
        let queue = Arc::new(ArrayQueue::new(96_000));
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(State::default());
        let listener = Listener::load(&model, RATE).unwrap();
        let ear = {
            let (stop, state, practice, queue) = (
                Arc::clone(&stop),
                Arc::clone(&state),
                Arc::clone(&songs.practice),
                Arc::clone(&queue),
            );
            std::thread::spawn(move || hear(&stop, &state, &practice, &queue, listener))
        };
        // The audio thread: a block each hundredth of a second, with the
        // microphone's hundredth of a second beside it.
        let (mut now, mut out) = (None, Vec::new());
        let started = Instant::now();
        let (mut behind, mut blocks) = (0.0f64, 0usize);
        let length = songs.status().map_or(0.0, |s| s.2);
        for block in signal.chunks(480) {
            for &x in block {
                let _ = queue.force_push(x);
            }
            out.clear();
            songs.process(&mut now, RATE, 480, &mut out);
            blocks += 1;
            let played = blocks as f64 * 0.01;
            // Until it ends: the recording rings on after.
            if let Some((_, at, _)) = songs.status().filter(|s| s.1 < length - 0.5) {
                behind = behind.max(played - at);
            }
            let due = started + Duration::from_secs_f64(played);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        stop.store(true, Ordering::Relaxed);
        ear.join().unwrap().unwrap();
        let at = songs.status().map_or(length, |s| s.1);
        eprintln!("the song got to {at:.2} s of {length:.2} s, {behind:.2} s behind at most");
        assert!(at >= length - 1.0, "it stood at {at:.2} s of {length:.2} s");
        assert!(behind < 0.5, "{behind:.2} s behind its player");
    }
}
