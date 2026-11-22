//! Turning a piano recording into a MIDI song, as the Songs tab shows it:
//! "Transcribe a recording…" or a link pasted to one online (YouTube and
//! the other sites yt-dlp reads), and whether to isolate its piano first
//! (from a voice and a band), then its progress and "Cancel", then the
//! song it made (which the Songs tab lists and plays) or why it made none.

use mui::prelude::*;

use crate::kit::{self, Icon, button, latch};
use crate::theme::{SPACE, TEXT, TIGHT, secondary};

/// What the Songs tab shows of transcribing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcribing {
    /// What it is doing to which recording ("Isolating the piano in …",
    /// "Transcribing …"), and how far it is, 0 to 1.
    pub job: Option<(String, f64)>,
    /// What the last one did: the song it made, or why it made none.
    pub last: Option<String>,
    /// Whether the transcription model is installed.
    pub ready: bool,
    /// Whether the separation model, which isolates the piano, is.
    pub separator: bool,
}

/// What the player asked of transcribing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    /// Pick a recording to transcribe.
    Pick,
    /// Download the recording at this link and transcribe it.
    Link(String),
    Cancel,
    /// Isolate the piano before transcribing (true), or not.
    Isolate(bool),
}

/// The tooltip on the button: what it does and what it takes.
const TIP: &str = "Turn a piano recording (WAV, AIFF, MP3, M4A, FLAC, Ogg) into a MIDI song with its notes, \
    dynamics and pedal, then play it. You can also drop a recording on the window. \
    Transcription: Kong et al., ByteDance, CC BY 4.0";

/// The tooltip on the link field.
const TIP_LINK: &str = "Paste a link to a recording online (YouTube, SoundCloud, Vimeo and the many other \
    sites yt-dlp reads) and press Transcribe: its audio is downloaded, then transcribed like a recording";

/// Whether `link` reads as a web address.
fn is_link(link: &str) -> bool {
    let link = link.trim();
    (link.starts_with("https://") || link.starts_with("http://"))
        && !link.contains(char::is_whitespace)
}

/// The Songs tab's transcribing row, `isolate` the piano or not, `link`
/// the one being pasted; what the player asked, into `out`.
pub fn control(
    ui: &mut Ui,
    t: &Transcribing,
    isolate: bool,
    link: &mut String,
    out: &mut Vec<Do>,
) -> El {
    if let Some((what, done)) = &t.job {
        let cancel = button(ui, "transcribe-cancel", "Cancel", false);
        if cancel.changed {
            out.push(Do::Cancel);
        }
        let pct = format!("{:.0}%", (done * 100.).clamp(0., 100.));
        return col![
            row![
                caption(what.clone())
                    .lines(1)
                    .min_w(0)
                    .grow(1)
                    .tip(what.clone()),
                caption(pct).reserve("100%").fill(secondary()),
            ]
            .gap(TIGHT)
            .align(Align::Center),
            row![
                kit::meter(*done, TEXT * 4.).grow(1).w(0.),
                cancel.el.tip("Stop transcribing; nothing is kept"),
            ]
            .gap(TIGHT)
            .align(Align::Center),
        ]
        .gap(TIGHT)
        .pad(kit::edges(TIGHT, SPACE, TIGHT, SPACE))
        .shrink(0)
        .id("transcribing");
    }
    let go = button(ui, "transcribe", "Transcribe a recording…", false);
    if go.changed && t.ready {
        out.push(Do::Pick);
    }
    let tip = if t.ready {
        TIP
    } else {
        "Transcription needs its model, piano-transcription.onnx, which is not installed (see tools/transcribe-model)"
    };
    let tip_isolate = if t.separator {
        "Isolate the piano first: voices, drums, bass and other instruments are separated out \
         (BS-RoFormer, on the GPU), so only the piano becomes notes. Turn it off for a solo piano recording; it is faster."
    } else {
        "Isolating the piano needs its model, piano-separation.safetensors, which is not installed (see tools/separate-model)"
    };
    let on = isolate && t.separator;
    let piano = latch(ui, "transcribe-isolate", "Piano only", tip_isolate, on);
    if piano.changed && t.separator {
        out.push(Do::Isolate(!isolate));
    }
    let field = kit::field_with(
        ui,
        "transcribe-link",
        "Or paste a YouTube link",
        Icon::Play,
        link,
    );
    let fetch = button(ui, "transcribe-link-go", "Transcribe", false);
    if fetch.changed && t.ready && is_link(link) {
        out.push(Do::Link(link.trim().to_owned()));
        link.clear();
    }
    let tip_fetch = if !t.ready {
        tip
    } else if is_link(link) {
        "Download this link's audio and transcribe it"
    } else {
        "Paste a link that starts with https:// first"
    };
    let mut items = vec![
        row![go.el.tip(tip).grow(1), piano.el.tip(tip_isolate)].gap(TIGHT),
        row![
            field.el.tip(TIP_LINK).grow(1).min_w(0),
            fetch.el.tip(tip_fetch)
        ]
        .gap(TIGHT)
        .align(Align::Center),
    ];
    if let Some(last) = &t.last {
        items.push(row![
            caption(last.clone())
                .fill(secondary())
                .lines(1)
                .min_w(0)
                .tip(last.clone())
                .id("transcribe-last"),
            spacer()
        ]);
    }
    col(items)
        .gap(TIGHT)
        .pad(kit::edges(TIGHT, SPACE, TIGHT, SPACE))
        .shrink(0)
        .id("transcribe-row")
}

#[cfg(test)]
mod tests {
    use super::is_link;

    #[test]
    fn a_link_is_a_web_address() {
        assert!(is_link("https://www.youtube.com/watch?v=jNQXAC9IVRw"));
        assert!(is_link("  https://youtu.be/jNQXAC9IVRw\n"));
        assert!(!is_link("youtube.com/watch?v=x"));
        assert!(!is_link("https://a b"));
        assert!(!is_link(""));
    }
}
