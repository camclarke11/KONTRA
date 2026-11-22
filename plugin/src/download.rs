//! A recording online fetched to transcribe ([`crate::transcribe`]): its
//! audio downloaded by yt-dlp, as Media Tools does, from YouTube or any
//! of the other sites yt-dlp reads, into a folder of its own. yt-dlp and
//! FFmpeg are found on the `PATH` or where Homebrew, pip and Media Tools
//! put them, since an app opened from the Finder has a short `PATH`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Where yt-dlp and FFmpeg may be besides the `PATH`, under the home folder
/// when relative.
const PLACES: [&str; 6] = [
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/opt/local/bin",
    ".local/bin",
    "media-tools/.venv/bin",
    "media-tools/.tools/bin",
];

/// The program `name`: `KONTRA_<NAME>` when set, or the first found on the
/// `PATH` or in [`PLACES`].
fn find(name: &str) -> Option<PathBuf> {
    let var = format!("KONTRA_{}", name.to_uppercase().replace('-', "_"));
    if let Some(path) = std::env::var_os(var).map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let home = dirs::home_dir().unwrap_or_default();
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(PLACES.iter().map(|p| home.join(p)))
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// From a yt-dlp progress line, `KONTRA <done> <total> <estimate>`, how
/// much of the download is done, 0 to 1.
fn done(line: &str) -> Option<f64> {
    let mut words = line.strip_prefix("KONTRA ")?.split_whitespace();
    let have: f64 = words.next()?.parse().ok()?;
    let total = words.find_map(|w| w.parse::<f64>().ok())?;
    (total > 0.).then(|| (have / total).clamp(0., 1.))
}

/// What yt-dlp said went wrong, in a line.
fn why(said: &str) -> String {
    let line = said
        .lines()
        .rev()
        .find(|l| l.contains("ERROR"))
        .or_else(|| said.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("it stopped");
    let line = line.trim().trim_start_matches("ERROR:").trim();
    format!("the link could not be downloaded: {line}")
}

/// The audio of the recording at `link`, downloaded into `into` (which it
/// makes) and named for its title; `progress` told how far it is, 0 to 1,
/// and `cancel` stops it.
///
/// # Errors
/// When yt-dlp is missing, the link cannot be read, or it was cancelled.
pub fn audio(
    link: &str,
    into: &Path,
    progress: &dyn Fn(f64),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let yt_dlp = find("yt-dlp").ok_or(
        "transcribing a link needs yt-dlp, which was not found (install it with: brew install yt-dlp)",
    )?;
    std::fs::create_dir_all(into).map_err(|e| format!("{}: {e}", into.display()))?;
    let mut command = Command::new(yt_dlp);
    command
        .args(["--no-playlist", "--newline", "--no-warnings", "--progress"])
        .args(["--progress-template", "download:KONTRA %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"])
        .args(["--print", "after_move:filepath"])
        .arg("-o")
        .arg(into.join("%(title).150B.%(ext)s"));
    // With FFmpeg any audio becomes AAC in M4A, which the transcription
    // reads; without it only an M4A or MP4 the site offers will do.
    match find("ffmpeg") {
        Some(ffmpeg) => {
            command
                .args(["-f", "bestaudio[ext=m4a]/bestaudio/best"])
                .args(["-x", "--audio-format", "m4a", "--ffmpeg-location"])
                .arg(ffmpeg);
        }
        None => {
            command.args(["-f", "bestaudio[ext=m4a]/bestaudio[ext=mp3]/best[ext=mp4]"]);
        }
    }
    let mut child = command
        .arg("--")
        .arg(link)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("yt-dlp did not start: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // What it prints: progress, then the file it made.
    let (lines, heard) = std::sync::mpsc::channel();
    let reading = std::thread::spawn(move || {
        for line in stdout.into_iter().flat_map(|o| BufReader::new(o).lines()) {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let complaining = std::thread::spawn(move || {
        let mut said = String::new();
        if let Some(e) = stderr {
            for line in BufReader::new(e).lines().map_while(Result::ok) {
                said.push_str(&line);
                said.push('\n');
            }
        }
        said
    });
    let mut file = None;
    let status = loop {
        while let Ok(line) = heard.try_recv() {
            if let Some(d) = done(&line) {
                progress(d);
            } else if !line.trim().is_empty() {
                file = Some(PathBuf::from(line.trim()));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("yt-dlp: {e}")),
        }
    };
    let _ = reading.join();
    for line in heard.try_iter() {
        if done(&line).is_none() && !line.trim().is_empty() {
            file = Some(PathBuf::from(line.trim()));
        }
    }
    let said = complaining.join().unwrap_or_default();
    if !status.success() {
        return Err(why(&said));
    }
    file.filter(|f| f.is_file())
        .ok_or_else(|| "the link was downloaded, but its audio was not found".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_read_from_its_lines() {
        assert_eq!(done("KONTRA 50 200 NA"), Some(0.25));
        assert_eq!(done("KONTRA 50 NA 100"), Some(0.5));
        assert_eq!(done("KONTRA 50 NA NA"), None);
        assert_eq!(done("/Music/Me at the zoo.m4a"), None);
    }

    #[test]
    fn its_error_is_said_in_a_line() {
        let said = "[youtube] x: Downloading webpage\nERROR: [youtube] x: Video unavailable\n";
        assert_eq!(
            why(said),
            "the link could not be downloaded: [youtube] x: Video unavailable"
        );
    }
}
