//! Scores practice by ear against a recording of a song being played: of
//! the chords the song would wait for, how many were heard and how late,
//! and what was heard that was not played.
//!
//! `cargo run --release -p kontra-transcribe --example ear -- <audio> <notes.csv> [hands] [transpose]`
//!
//! `notes.csv` is the song, `start,end,key,velocity,voice` a line.
//! `hands` is `both`, `right` or `left` (by voice when there are two, else
//! split at middle C); the other hand's notes are taken as the song's own,
//! played aloud. `transpose` moves the keys *wanted* that many semitones
//! from those played, so that every chord heard is a mistake. `STRICT=1`
//! wants every key of a chord; `VERBOSE=1` lists what went wrong.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::expect_used,
    reason = "a bench"
)]

use kontra_transcribe::live::{Keys, Listener};

#[derive(Clone, Copy)]
struct Note {
    start: f64,
    key: u8,
    voice: u8,
}

fn bit(key: u8) -> Keys {
    1 << (key & 127)
}

fn keys(set: Keys) -> Vec<u8> {
    (0..128u8).filter(|&k| set & bit(k) != 0).collect()
}

const RATE: u32 = 48_000;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hands = args.get(2).map_or("both", String::as_str);
    let transpose: i32 = args.get(3).and_then(|t| t.parse().ok()).unwrap_or(0);
    let verbose = std::env::var_os("VERBOSE").is_some();
    let mut notes: Vec<Note> = std::fs::read_to_string(&args[1])
        .unwrap()
        .lines()
        .map(|l| {
            let f: Vec<&str> = l.split(',').collect();
            Note {
                start: f[0].parse().unwrap(),
                key: f[2].parse().unwrap(),
                voice: f[4].parse().unwrap(),
            }
        })
        .collect();
    notes.sort_by(|a, b| a.start.total_cmp(&b.start));
    // The hands, as practice has them.
    let mut sums = std::collections::BTreeMap::<u8, (f64, f64)>::new();
    for n in &notes {
        let s = sums.entry(n.voice).or_default();
        *s = (s.0 + f64::from(n.key), s.1 + 1.0);
    }
    let mean = |v: &u8| sums[v].0 / sums[v].1;
    let high = *sums
        .keys()
        .max_by(|a, b| mean(a).total_cmp(&mean(b)))
        .unwrap();
    let low = *sums
        .keys()
        .min_by(|a, b| mean(a).total_cmp(&mean(b)))
        .unwrap();
    let mine = |n: &Note| match (hands, high != low) {
        ("right", true) => n.voice == high,
        ("left", true) => n.voice == low,
        ("right", false) => n.key >= 60,
        ("left", false) => n.key < 60,
        _ => true,
    };
    // The chords: the hand's notes within 60 ms of a first.
    let mut chords: Vec<(f64, Keys)> = Vec::new();
    for n in notes.iter().filter(|n| mine(n)) {
        let key = (i32::from(n.key) + transpose).clamp(0, 127) as u8;
        match chords.last_mut() {
            Some((at, keys)) if n.start < *at + 0.06 => *keys |= bit(key),
            _ => chords.push((n.start, bit(key))),
        }
    }
    // Transposed, a chord with a key that really is played about then
    // proves nothing.
    if transpose != 0 {
        chords.retain(|&(at, want)| {
            !(notes.iter())
                .any(|n| want & bit(n.key) != 0 && (at - 0.5..at + 0.4).contains(&n.start))
        });
    }
    let path = std::path::Path::new(&args[0]);
    let [l, r] = kontra_transcribe::audio::read_stereo(path, RATE).unwrap();
    let signal: Vec<f32> = l.iter().zip(&r).map(|(a, b)| (a + b) * 0.5).collect();
    let model = kontra_transcribe::model_path().expect("no model: set KONTRA_TRANSCRIBE_MODEL");
    let mut listener = Listener::load(&model, f64::from(RATE)).unwrap();
    listener.forgiving = std::env::var_os("STRICT").is_none();
    let hop = RATE as usize / 100;
    let (mut next, mut have, mut passed) = (0usize, 0 as Keys, 0usize);
    // How late each chord was heard; None when it was not.
    let mut heard: Vec<Option<f64>> = Vec::new();
    // Keys flagged as wrong: those really played about then, and not.
    let (mut flags, mut ghosts) = (0usize, 0usize);
    let mut before = 0.0;
    let started = std::time::Instant::now();
    for (n, block) in signal.chunks(hop).enumerate() {
        let now = (n + 1) as f64 * hop as f64 / f64::from(RATE);
        // Not heard 0.3 s after it was played: the player would strike it
        // again; here it is counted missed, and the chords played while
        // it was waited for are passed over.
        if next < chords.len() && now > chords[next].0 + 0.3 {
            if verbose {
                eprintln!(
                    "{:8.2}  missed {:?} (heard {:?})",
                    chords[next].0,
                    keys(chords[next].1),
                    keys(have)
                );
            }
            heard.push(None);
            next += 1;
            have = 0;
            while next < chords.len() && chords[next].0 < now - 0.02 {
                next += 1;
                passed += 1;
            }
        }
        let want = chords.get(next).map_or(0, |c| c.1);
        // What the song itself played since the last block.
        let sung = (notes.iter())
            .filter(|n| !mine(n) && n.start > before && n.start <= now)
            .fold(0, |k, n| k | bit(n.key));
        before = now;
        if sung != 0 {
            listener.sang(sung);
        }
        let h = listener.hear(block, want, have).unwrap();
        for key in keys(h.wrong) {
            let real =
                (notes.iter()).any(|n| n.key == key && (now - 0.3..now + 0.05).contains(&n.start));
            if real {
                flags += 1;
            } else {
                ghosts += 1;
                if verbose {
                    eprintln!("{now:8.2}  ghost {key}");
                }
            }
        }
        have |= h.struck;
        if want != 0 && have & want == want {
            let late = now - chords[next].0;
            if verbose && (!(-0.1..0.3).contains(&late) || transpose != 0) {
                eprintln!(
                    "{:8.2}  {:?} heard {late:+.2} s",
                    chords[next].0,
                    keys(want)
                );
            }
            heard.push(Some(late));
            next += 1;
            have = 0;
        }
    }
    let took = started.elapsed().as_secs_f64();
    let seconds = signal.len() as f64 / f64::from(RATE);
    if transpose != 0 {
        let wrong = heard.iter().flatten().count();
        println!(
            "{:5} chords: {:5.1}% wrongly heard ({wrong})",
            heard.len(),
            100.0 * wrong as f64 / heard.len().max(1) as f64
        );
        return;
    }
    let mut good: Vec<f64> = (heard.iter().flatten().copied())
        .filter(|l| (-0.1..0.3).contains(l))
        .collect();
    good.sort_by(f64::total_cmp);
    let early = heard.iter().flatten().filter(|&&l| l < -0.1).count();
    let missed = heard.iter().filter(|h| h.is_none()).count();
    let at = |q: f64| {
        good.get(((good.len() as f64 - 1.0) * q) as usize)
            .copied()
            .unwrap_or(f64::NAN)
    };
    println!(
        "{:5} chords: {:5.1}% heard (median {:3.0} ms, 90% {:3.0} ms), {missed:4} missed, {early:3} early, \
         {passed:4} passed over; wrong keys flagged: {flags} played, {ghosts} not ({:.1} a minute); \
         {:.0}% of a core",
        heard.len(),
        100.0 * good.len() as f64 / heard.len().max(1) as f64,
        at(0.5) * 1000.0,
        at(0.9) * 1000.0,
        ghosts as f64 * 60.0 / seconds,
        100.0 * took / seconds,
    );
}
