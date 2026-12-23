//! The "Continue the last meeting" shortcut (`continue_notes_doc`), shared by
//! the Google Docs and NoteCraft targets, and the steps both runners take to
//! pick a meeting's notes up again.
//!
//! A press with nothing recording starts a Meeting capture and records that it
//! should continue. The target's runner takes that request as its notes run
//! begins, reads which note the last meeting used (each target keeps its own
//! record: Google Docs in `google-docs-rollover.json`, beside its period doc;
//! NoteCraft in `notecraft-last-meeting.json`), and runs core again on that
//! note. Core keeps its capture state per note, so it finds the tab or page it
//! made and writes on in it. During a capture a press only says "Already
//! taking notes".

use serde::{de::DeserializeOwned, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::shorthand::google::runner::{self as google_runner, EngineCommand};
use crate::shorthand::google::NotesTarget;
use crate::shorthand::mode::Mode;

/// The "continue notes in the last meeting doc" shortcut's binding id.
pub const CONTINUE_BINDING_ID: &str = "continue_notes_doc";

/// Registered only while Google Docs or NoteCraft is the notes target: it
/// does nothing for Obsidian, and a global shortcut that does nothing still
/// takes the combo from every other app.
pub fn continue_binding_active(settings: &crate::settings::AppSettings) -> bool {
    matches!(
        settings.notes_target,
        crate::shorthand::google::NotesTarget::GoogleDocs
            | crate::shorthand::google::NotesTarget::NoteCraft
    )
}

/// Registers or unregisters the shortcut after the notes target changed.
pub fn sync_continue_binding(
    app: &tauri::AppHandle,
    before: &crate::settings::AppSettings,
    after: &crate::settings::AppSettings,
) -> Result<(), String> {
    let now = continue_binding_active(after);
    if continue_binding_active(before) == now {
        return Ok(());
    }
    let Some(binding) = after.bindings.get(CONTINUE_BINDING_ID).cloned() else {
        return Ok(());
    };
    if now {
        crate::shortcut::register_shortcut(app, binding)
    } else {
        crate::shortcut::unregister_shortcut(app, binding)
    }
}

/// How long "Already taking notes" stays up: the overlay's own notice hold.
const ALREADY_TAKING_NOTES_HOLD: Duration = Duration::from_secs(4);

/// With nothing recording, a press starts a Meeting capture that continues in
/// the last doc; with no earlier doc, that meeting goes where the layout and
/// rollover put it. While any capture runs, the capture is left alone and a
/// brief "Already taking notes" notice says why nothing happened.
pub fn on_continue_shortcut(app: &tauri::AppHandle, is_pressed: bool) {
    if !is_pressed {
        return;
    }
    let recording = tauri::Manager::try_state::<
        std::sync::Arc<crate::managers::audio::AudioRecordingManager>,
    >(app)
    .is_some_and(|audio| audio.is_recording());
    if recording {
        show_already_taking_notes(app);
        return;
    }
    let has_last = has_last_meeting(app);
    if has_last {
        // Recorded before the start, so the meeting finds it as its notes
        // run begins.
        request_continue(Instant::now());
    }
    log::info!("Continue notes: starting a meeting (continuing: {has_last})");
    crate::shorthand::tray_modes::start(app, crate::shorthand::mode::Mode::Meeting);
}

/// The same channel live typing uses to refuse a press during a capture: the
/// overlay belongs to the running meeting, so the notice goes to the app and
/// the tray instead, and clears itself.
fn show_already_taking_notes(app: &tauri::AppHandle) {
    use crate::notices::{self, Notice, NoticeCode, NoticeSource};
    notices::raise_without_overlay(
        app,
        Notice::new(NoticeCode::AlreadyTakingNotes, NoticeSource::Model),
    );
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(ALREADY_TAKING_NOTES_HOLD);
        notices::clear_matching(
            &app,
            NoticeSource::Model,
            Some(NoticeCode::AlreadyTakingNotes),
        );
    });
}

/// When the shortcut last started a meeting meant to continue in the last
/// doc. Taken once by that meeting's notes run.
static CONTINUE_REQUESTED: Mutex<Option<Instant>> = Mutex::new(None);

/// A request older than this is dropped rather than taken: the capture it
/// started never reached the notes run (it failed to start, or was not a
/// Google Docs meeting), and a later, ordinary meeting must not continue.
const CONTINUE_REQUEST_TTL: Duration = Duration::from_secs(30);

fn request_continue(now: Instant) {
    *CONTINUE_REQUESTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(now);
}

/// Forgets a request whose meeting didn't start (the last one was still being
/// finished, say), so the next ordinary meeting gets notes of its own.
pub fn withdraw_continue_request() {
    *CONTINUE_REQUESTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
}

/// Whether the meeting starting now was started by the shortcut to continue.
pub fn take_continue_request(now: Instant) -> bool {
    let requested = CONTINUE_REQUESTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    requested.is_some_and(|at| now.saturating_duration_since(at) <= CONTINUE_REQUEST_TTL)
}

/// Whether the current target has a meeting to go back to.
fn has_last_meeting(app: &tauri::AppHandle) -> bool {
    match crate::settings::get_settings(app).notes_target {
        NotesTarget::NoteCraft => crate::shorthand::notecraft::has_last_meeting(app),
        _ => crate::portable::app_data_dir(app).ok().is_some_and(|dir| {
            crate::shorthand::google::rollover::read(
                &crate::shorthand::google::rollover::state_path(&dir),
            )
            .last
            .is_some()
        }),
    }
}

/// The note a meeting writes: the last meeting's when continuing, so core
/// finds the tab or page it made for that note; else a new one.
pub fn note_title(
    folder: &Path,
    started: chrono::DateTime<chrono::Local>,
    mode: Mode,
    continuing: Option<&str>,
) -> String {
    match continuing {
        Some(title) => title.to_string(),
        None => google_runner::unique_title(folder, started, mode),
    }
}

/// Makes the meeting's note with core's `init-note`, unless it is already
/// there: a continued meeting's note is, and init-note refuses to overwrite a
/// note. Only a missing one (the app data folder was cleared) is made again,
/// under the same name, so core's capture state still finds its tab or page.
pub fn init_note(
    engine: &EngineCommand,
    folder: &Path,
    note: &str,
    title: &str,
) -> Result<(), String> {
    if folder.join(note).exists() {
        return Ok(());
    }
    let output = engine
        .command()
        .args(["init-note", "--vault"])
        .arg(folder)
        .args(["--note", note, "--title", title])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't start the notes engine: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr: Vec<String> = String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(String::from)
        .collect();
    Err(google_runner::failure_message(
        &stderr,
        output.status.code(),
    ))
}

/// A missing or unreadable record is none: the worst case is a new tab, doc
/// or page.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    std::fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each shortcut backend keeps its own list of what to register. One that
    /// forgets this shortcut takes the combo from every other app and, with
    /// Obsidian as the target, starts a meeting.
    #[test]
    fn every_shortcut_backend_leaves_it_out_for_obsidian() {
        for (file, source) in [
            ("tauri_impl.rs", include_str!("../shortcut/tauri_impl.rs")),
            ("handy_keys.rs", include_str!("../shortcut/handy_keys.rs")),
            ("mod.rs", include_str!("../shortcut/mod.rs")),
            ("secure_input.rs", include_str!("../secure_input.rs")),
        ] {
            assert!(
                source.contains("continue_notes::continue_binding_active("),
                "{file} registers the continue shortcut whatever the notes target is"
            );
        }
    }

    #[test]
    fn the_started_meeting_takes_the_request_once_and_a_stale_one_is_dropped() {
        let t0 = Instant::now();
        take_continue_request(t0);
        request_continue(t0);
        assert!(take_continue_request(t0 + Duration::from_secs(2)));
        assert!(!take_continue_request(t0 + Duration::from_secs(3)));
        // A start that never reached the notes run must not make a later,
        // ordinary meeting continue.
        request_continue(t0);
        assert!(!take_continue_request(
            t0 + CONTINUE_REQUEST_TTL + Duration::from_secs(1)
        ));
        assert!(!take_continue_request(t0 + Duration::from_secs(1)));
        // Nor must one that was refused, however soon after.
        request_continue(t0);
        withdraw_continue_request();
        assert!(!take_continue_request(t0 + Duration::from_secs(1)));
    }

    #[test]
    fn continuing_keeps_the_last_note_and_a_new_meeting_gets_a_new_one() {
        let folder = std::env::temp_dir().join(format!("continue-notes-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let started = chrono::Local::now();
        assert_eq!(
            note_title(
                &folder,
                started,
                Mode::Meeting,
                Some("Meeting 2026-12-21 0900")
            ),
            "Meeting 2026-12-21 0900"
        );
        assert_ne!(
            note_title(&folder, started, Mode::Meeting, None),
            "Meeting 2026-12-21 0900"
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn records_round_trip_and_a_broken_one_reads_as_none() {
        let dir = std::env::temp_dir().join(format!("continue-json-{}", std::process::id()));
        let path = dir.join("nested").join("last.json");
        assert_eq!(read_json::<Vec<String>>(&path), None);
        write_json(&path, &vec!["a".to_string()]).unwrap();
        assert_eq!(read_json::<Vec<String>>(&path), Some(vec!["a".to_string()]));
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read_json::<Vec<String>>(&path), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
