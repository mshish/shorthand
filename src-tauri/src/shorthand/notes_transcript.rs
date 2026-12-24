//! What becomes of a meeting's transcript when its notes go to Google Docs or
//! NoteCraft. Shared by both runners.
//!
//! Core writes the transcript to a file in the app's data folder while it
//! takes the notes. That file is the only copy of what was said until the
//! notes are finished, so it is always written; with "Save transcripts" off
//! for the mode in use, core deletes it once they are (`--discard-transcript`).
//! When the notes fail, core keeps it and says where, and so does the app: the
//! setting promises that no transcript stays behind.

use std::path::Path;
use tauri::AppHandle;

use crate::notices::{self, Notice, NoticeCode, NoticeSource};
use crate::settings::AppSettings;
use crate::shorthand::mode::Mode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TranscriptPlan {
    /// Core also puts a copy with the notes: a "Transcript" tab or page.
    copy_with_notes: bool,
    /// Core deletes its transcript file once the notes are finished.
    discard: bool,
}

impl TranscriptPlan {
    pub(crate) fn new(settings: &AppSettings, mode: Mode) -> Self {
        let saved =
            crate::shorthand::dictation::apply_mode(settings.clone(), mode).save_transcripts;
        Self {
            // The copy has always followed Meeting mode's switch, for Assisted
            // notes too. That mode saves by default, so its own switch may
            // hold the copy back but not start one: nobody asked for their
            // transcript to begin appearing in their doc.
            copy_with_notes: saved && settings.save_transcripts,
            discard: !saved,
        }
    }

    /// `copy_flag` is the sink's own: `--google-transcript`, say.
    pub(crate) fn push_args(self, args: &mut Vec<String>, copy_flag: &str) {
        if self.copy_with_notes {
            args.push(copy_flag.into());
        }
        if self.discard {
            args.push("--discard-transcript".into());
        }
    }
}

/// The line core prints when it kept a transcript it was told to discard:
/// `transcript-kept: /path/to/transcript.md`.
const TRANSCRIPT_KEPT_PREFIX: &str = "transcript-kept: ";

pub(crate) fn kept_path(line: &str) -> Option<&str> {
    line.strip_prefix(TRANSCRIPT_KEPT_PREFIX)
        .map(str::trim)
        .filter(|path| !path.is_empty())
}

/// `reason` the notes failed or fell short, and where the transcript is.
pub(crate) fn with_kept_transcript(reason: String, kept: Option<&str>) -> String {
    match kept {
        Some(path) => format!(
            "{reason} The transcript was kept in {}",
            Path::new(path).display()
        ),
        None => reason,
    }
}

/// The notes were saved, but the transcript is still on the computer although
/// saving is off. `tail` is what core said last, which is why.
pub(crate) fn report_kept(app: &AppHandle, tail: &[String], path: &str) {
    let reason = tail.last().cloned().unwrap_or_default();
    log::warn!("Notes finished, but their transcript was kept: {reason}");
    notices::raise_without_overlay(
        app,
        Notice::new(NoticeCode::TranscriptKept, NoticeSource::Notes)
            .with_detail(format!("{reason} {path}").trim().to_string()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(meetings_saved: bool, assisted_saved: bool, mode: Mode) -> Vec<String> {
        let mut settings = crate::settings::get_default_settings();
        settings.save_transcripts = meetings_saved;
        settings.assisted_notes.enabled = true;
        settings.assisted_notes.save_transcripts = assisted_saved;
        let mut args = Vec::new();
        TranscriptPlan::new(&settings, mode).push_args(&mut args, "--copy");
        args
    }

    #[test]
    fn each_mode_goes_by_its_own_switch() {
        assert_eq!(
            args(false, true, Mode::Meeting),
            ["--discard-transcript"],
            "Assisted notes saving is no reason to keep a meeting's transcript"
        );
        assert_eq!(args(true, false, Mode::Meeting), ["--copy"]);
        assert_eq!(
            args(true, false, Mode::AssistedNotes),
            ["--discard-transcript"],
            "a meeting setting must not put an assisted notes transcript in the doc"
        );
        assert_eq!(args(true, true, Mode::AssistedNotes), ["--copy"]);
    }

    #[test]
    fn assisted_notes_saving_by_default_adds_nothing_to_the_doc() {
        assert!(args(false, true, Mode::AssistedNotes).is_empty());
    }

    #[test]
    fn a_kept_transcript_is_named_with_the_reason() {
        let kept = kept_path("transcript-kept: /data/Transcripts/2026-12-24 0900.md");
        assert_eq!(kept, Some("/data/Transcripts/2026-12-24 0900.md"));
        assert_eq!(kept_path("Could not reach Google."), None);
        let message = with_kept_transcript("Could not reach Google.".into(), kept);
        assert!(message.starts_with("Could not reach Google. "));
        assert!(message.ends_with("/data/Transcripts/2026-12-24 0900.md"));
        assert_eq!(with_kept_transcript("Stopped.".into(), None), "Stopped.");
    }
}
