//! Starts shorthand-core's `capture --sink google` when a meeting begins and
//! Google Docs is the notes target. Core attaches to this app's follow-stream
//! (`shorthand --follow-stream json`), fills a new tab in the connected doc
//! as the meeting goes, and exits after that one recording
//! (`--exit-after-session`, core 0.24.5 or later).
//!
//! Core needs a markdown note to anchor a capture, so each meeting gets one
//! in `<app data>/google-docs-notes/`, named for the meeting's start time.
//! The doc tab takes the same name. That folder also holds core's transcript
//! sidecars.
//!
//! With "a doc per meeting" (`GoogleDocsLayout::DocPerMeeting`) the app
//! first creates that meeting's own doc in the meeting notes folder, named
//! the same way, and hands core its id (`--google-document`, in the core
//! release after 0.24.4), so core writes into the doc's one tab instead of adding a tab.
//!
//! With a daily or weekly rollover (`rollover::GoogleDocsRollover`), the app
//! picks or makes the doc and hands core its id with `--google-tab-in` (core
//! 0.25.1), so core adds the meeting's tab there. When the
//! `continue_notes_doc` shortcut armed this meeting, the app runs core on the
//! last meeting's note with that meeting's doc, and core writes on in the tab
//! it already made for the note. See `rollover.rs`.
//!
//! When Meeting mode's "Save transcripts" setting is on, core also gets
//! `--google-transcript` and keeps the transcript in a "Transcript" tab: a
//! child of the meeting's tab, or a top-level tab in a meeting's own doc.
//! With saving off for the mode in use, core deletes its transcript file once
//! the notes are finished. See `notes_transcript.rs`.
//!
//! The engine is the `shorthand-notes` binary bundled next to the app (see
//! `scripts/build-notes-engine.sh`), or whatever `SHORTHAND_NOTES_BIN` names
//! (a `.mjs`/`.js` file runs under `node`), for development.

use serde::Serialize;
use specta::Type;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

use super::rollover::{self, KnownDoc, Plan};
use super::NotesTarget;
use crate::notices::{self, Notice, NoticeCode, NoticeSource};
use crate::shorthand::mode::Mode;
use crate::shorthand::notes_transcript::{self, TranscriptPlan};

const ENGINE_NAME: &str = "shorthand-notes";
const NOTES_FOLDER: &str = "google-docs-notes";

#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastRun {
    Running { title: String },
    Finished { title: String },
    Failed { title: String, message: String },
}

static LAST_RUN: Mutex<Option<LastRun>> = Mutex::new(None);

pub fn last_run() -> Option<LastRun> {
    LAST_RUN.lock().ok().and_then(|run| run.clone())
}

fn set_last_run(app: &AppHandle, run: LastRun) {
    if let Ok(mut slot) = LAST_RUN.lock() {
        *slot = Some(run);
    }
    super::notify_status_changed(app);
}

/// Tells the overlay that the doc a meeting's notes go to changed. The
/// payload is that doc, or `null` once the meeting's notes are done.
pub const DESTINATION_EVENT: &str = "notes-destination-changed";

/// What the overlay shows of the doc a running meeting writes to. The link
/// itself stays here: `open_notes_destination` opens it, so the overlay never
/// hands the app a URL to open.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct NotesDestination {
    /// The doc's name, when it is known.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Destination {
    name: Option<String>,
    url: String,
    /// Tells apart two meetings that write to the same doc.
    run: u64,
}

static DESTINATION: Mutex<Option<Destination>> = Mutex::new(None);
static NEXT_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn notes_destination() -> Option<NotesDestination> {
    DESTINATION
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .map(|d| NotesDestination { name: d.name })
}

pub fn notes_destination_url() -> Option<String> {
    DESTINATION
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|d| d.url.clone()))
}

/// Shows the meeting's doc in the overlay for as long as this lives. Dropping
/// it, on any way out of `run_meeting`, takes the doc away again, unless a
/// later meeting has replaced it meanwhile.
struct ShownDestination<'a> {
    app: &'a AppHandle,
    run: u64,
}

impl<'a> ShownDestination<'a> {
    fn show(app: &'a AppHandle, name: Option<String>, document_id: &str) -> Self {
        let run = NEXT_RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut slot) = DESTINATION.lock() {
            *slot = Some(Destination {
                name: name.clone(),
                url: super::document_url(document_id),
                run,
            });
        }
        let _ = app.emit(DESTINATION_EVENT, Some(NotesDestination { name }));
        Self { app, run }
    }
}

impl ShownDestination<'_> {
    /// Shows the doc under a new name, if this meeting is still the one shown.
    fn rename(&self, name: &str) {
        let renamed = DESTINATION
            .lock()
            .is_ok_and(|mut slot| match slot.as_mut() {
                Some(d) if d.run == self.run => {
                    d.name = Some(name.to_string());
                    true
                }
                _ => false,
            });
        if renamed {
            let _ = self.app.emit(
                DESTINATION_EVENT,
                Some(NotesDestination {
                    name: Some(name.to_string()),
                }),
            );
        }
    }
}

impl Drop for ShownDestination<'_> {
    fn drop(&mut self) {
        let cleared = DESTINATION.lock().is_ok_and(|mut slot| {
            let ours = slot.as_ref().is_some_and(|d| d.run == self.run);
            if ours {
                *slot = None;
            }
            ours
        });
        if cleared {
            let _ = self.app.emit(DESTINATION_EVENT, None::<NotesDestination>);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineCommand {
    pub program: PathBuf,
    pub leading_args: Vec<String>,
}

impl EngineCommand {
    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.leading_args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
            // The app can launch from the installer's "Launch" button, whose
            // process inherits a narrow PATH from the installer rather than
            // the user's full PATH. HKCU\Environment\PATH is where Windows
            // stores user-level PATH entries (added by tools like Codex or
            // Claude that install to %LOCALAPPDATA%); a Start-menu launch
            // expands it, but an installer-spawned launch does not. Merging it
            // in here makes CLIs the notes engine has to find (codex, claude,
            // cursor) discoverable on the first launch, not only after a
            // manual restart.
            if let Some(merged) = windows_user_path() {
                command.env("PATH", merged);
            }
        }
        command
    }
}

/// Builds the PATH the notes engine should run with, merging the current
/// process PATH with `HKCU\Environment\PATH` from the registry. Returns
/// `None` when the registry read fails, leaving the process PATH unchanged.
///
/// This is only needed on Windows. When the app is launched from the
/// installer's "Launch" button, the process inherits a narrow PATH from the
/// installer; the user's PATH additions (where tools like `codex` or `claude`
/// live) are in `HKCU\Environment` but are not expanded into that inherited
/// PATH. `windows_user_path` reads them and merges them in so the notes
/// engine can find user-installed CLIs on the first launch.
#[cfg(windows)]
fn windows_user_path() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let env = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Environment")
        .ok()?;
    let user_path: String = env.get_value("PATH").ok()?;
    // Expand %USERPROFILE% and similar variables that appear in registry PATH
    // entries, the same way Windows expands them on a normal login.
    let expanded = expand_env_vars(&user_path);
    let process_path = std::env::var("PATH").unwrap_or_default();
    // Append user entries that are not already in the process PATH. The
    // separator is `;` on Windows.
    let mut merged = process_path.clone();
    for entry in expanded.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        // Case-insensitive check: Windows paths are case-insensitive.
        let already = process_path
            .split(';')
            .any(|p| p.trim().eq_ignore_ascii_case(entry));
        if !already {
            if !merged.is_empty() {
                merged.push(';');
            }
            merged.push_str(entry);
        }
    }
    Some(merged)
}

/// Expands `%VAR%` references in `s` using the current process environment.
/// Unknown variables are left as-is, matching Windows' own behaviour.
#[cfg(windows)]
fn expand_env_vars(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        result.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        if let Some(end) = rest.find('%') {
            let var = &rest[..end];
            rest = &rest[end + 1..];
            match std::env::var(var) {
                Ok(val) => result.push_str(&val),
                Err(_) => {
                    result.push('%');
                    result.push_str(var);
                    result.push('%');
                }
            }
        } else {
            // Unclosed `%` — leave it verbatim.
            result.push('%');
            result.push_str(rest);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}

fn resolve_engine(
    override_path: Option<String>,
    app_exe: Option<PathBuf>,
) -> Option<EngineCommand> {
    if let Some(path) = override_path.filter(|p| !p.trim().is_empty()) {
        let path = PathBuf::from(path);
        let is_script = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mjs") || e.eq_ignore_ascii_case("js"));
        return Some(if is_script {
            EngineCommand {
                program: PathBuf::from("node"),
                leading_args: vec![path.to_string_lossy().into_owned()],
            }
        } else {
            EngineCommand {
                program: path,
                leading_args: Vec::new(),
            }
        });
    }
    // Tauri bundles an `externalBin` next to the app's own executable, with
    // the target-triple suffix it was built under removed.
    let bundled = app_exe?
        .parent()?
        .join(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    bundled.is_file().then_some(EngineCommand {
        program: bundled,
        leading_args: Vec::new(),
    })
}

pub fn engine_command() -> Option<EngineCommand> {
    resolve_engine(
        std::env::var("SHORTHAND_NOTES_BIN").ok(),
        std::env::current_exe().ok(),
    )
}

/// Notes given out since the app started. A note's file only appears once its
/// doc is ready, seconds later, so the folder alone can't say it is taken.
static NAMED_NOTES: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// "Meeting 2026-11-25 0930" (or "Notes …" for Assisted notes), with " 2",
/// " 3"… when that note already exists or another meeting has just been given
/// it. No characters that a file name or a doc tab would trip on.
pub(crate) fn unique_title(
    folder: &Path,
    started: chrono::DateTime<chrono::Local>,
    mode: Mode,
) -> String {
    let base = format!("{} {}", title_prefix(mode), started.format("%Y-%m-%d %H%M"));
    let mut named = NAMED_NOTES.lock().unwrap_or_else(PoisonError::into_inner);
    (1..)
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                format!("{base} {n}")
            }
        })
        .find(|title| {
            let note = folder.join(format!("{title}.md"));
            !note.exists() && named.insert(note)
        })
        .expect("an unused title always exists")
}

pub(crate) fn title_prefix(mode: Mode) -> &'static str {
    match mode {
        Mode::AssistedNotes => "Notes",
        Mode::Meeting | Mode::Dictation => "Meeting",
    }
}

/// Which doc core writes to when it is not the connected one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreDocument<'a> {
    /// A doc made for this meeting alone: core writes its first tab.
    Own(&'a str),
    /// A doc meetings share: core adds this meeting's tab to it, under the
    /// week's tab ("Nov 30 – Dec 6") when `week` is set, and then names it
    /// "Mon 11-30 - <title>" rather than "2026-11-30 - <title>".
    TabIn { id: &'a str, week: Option<&'a str> },
}

#[allow(clippy::too_many_arguments)]
fn capture_args(
    folder: &Path,
    note: &str,
    app_exe: &Path,
    agent_args: &[String],
    document: Option<CoreDocument>,
    transcript: TranscriptPlan,
    mode: Mode,
    guidance_file: Option<&Path>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "capture".into(),
        "--vault".into(),
        folder.to_string_lossy().into_owned(),
        "--note".into(),
        note.into(),
        "--enhance".into(),
        "--sink".into(),
        "google".into(),
    ];
    match document {
        Some(CoreDocument::Own(id)) => args.push(format!("--google-document={id}")),
        Some(CoreDocument::TabIn { id, week }) => {
            args.push(format!("--google-tab-in={id}"));
            if let Some(week) = week {
                args.push(format!("--google-tab-under={week}"));
                args.push("--google-tab-title-style=weekday".into());
            }
        }
        None => {}
    }
    transcript.push_args(&mut args, "--google-transcript");
    // One person thinking out loud, not a meeting: core picks the
    // assisted-notes guidance for the agent.
    if mode == Mode::AssistedNotes {
        args.push("--assisted-notes".into());
    }
    // The user's own note-taking prompt, in place of the engine's Default.
    // A file, not an argument, so a long prompt never meets a command-line
    // limit and never shows in a process list.
    if let Some(path) = guidance_file {
        args.push("--guidance-file".into());
        args.push(path.to_string_lossy().into_owned());
    }
    args.push("--shorthand".to_string());
    args.push(app_exe.to_string_lossy().into_owned());
    args.extend(agent_args.iter().cloned());
    args.push("--exit-after-session".into());
    args
}

/// Writes the note-taking prompt chosen for `mode` next to the note, when it
/// is one of the user's own. None means the engine's Default.
pub(crate) fn write_guidance_file(
    app: &AppHandle,
    folder: &Path,
    title: &str,
    mode: Mode,
) -> Result<Option<PathBuf>, String> {
    let settings = crate::settings::get_settings(app);
    let Some(prompt) = super::notes_prompts::selected_prompt(&settings, mode) else {
        return Ok(None);
    };
    let path = guidance_path(folder, title);
    std::fs::write(&path, prompt.prompt.trim()).map_err(|e| {
        format!(
            "Couldn't save the note-taking prompt to {}: {e}",
            path.display()
        )
    })?;
    Ok(Some(path))
}

fn guidance_path(folder: &Path, title: &str) -> PathBuf {
    folder.join(format!("{title}.guidance.md"))
}

/// The line core prints when the agent names the meeting:
/// `notes-title: 2026-11-25 - Q1 pricing review`.
const NOTES_TITLE_PREFIX: &str = "notes-title: ";

/// The meeting's new name, when `line` is core's naming line.
pub(crate) fn notes_title(line: &str) -> Option<&str> {
    line.strip_prefix(NOTES_TITLE_PREFIX)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// The last thing the engine said on stderr is the most useful reason; the
/// exit code is the fallback.
pub(crate) fn failure_message(stderr_tail: &[String], code: Option<i32>) -> String {
    stderr_tail
        .iter()
        .rev()
        .find(|line| !line.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| match code {
            Some(code) => format!("The notes engine stopped with exit code {code}."),
            None => "The notes engine was stopped.".to_string(),
        })
}

/// Why a capture in `mode` gets no notes when it should have some. Core reads
/// the recording as a follower, so it needs the mode's live output, and the
/// app's own listener behind it, which `published` says was asked for.
pub(crate) fn unpublished_reason(mode: Mode, published: bool) -> String {
    if published {
        return "Notes are written from the live transcript, which couldn't be shared with the note taker. Restart Shorthand and try again.".into();
    }
    let mode = match mode {
        Mode::AssistedNotes => "Assisted notes",
        Mode::Meeting | Mode::Dictation => "Meeting",
    };
    format!("Notes are written from the live transcript, which is off for {mode}. In Settings, turn on \"Advanced settings\", then \"Follow live transcript output\" under Modes.")
}

/// A capture stopped or cancelled this soon was a slip or a second thought, so
/// notes that never got going are not worth a notice.
const SHORTEST_NOTED_CAPTURE: Duration = Duration::from_secs(15);

/// One meeting's notes run, from the capture's side. Shared with NoteCraft.
pub(crate) struct NotesRun<'a> {
    app: &'a AppHandle,
    session: u64,
    began: Instant,
}

impl<'a> NotesRun<'a> {
    pub(crate) fn begin(app: &'a AppHandle, session: u64) -> Self {
        notices::clear(app, NoticeSource::Notes);
        Self {
            app,
            session,
            began: Instant::now(),
        }
    }

    /// Whether the capture these notes are for is still running. Getting a doc
    /// ready takes seconds, and by then another may have started: core follows
    /// whatever is recording, so it would write that one's notes a second time.
    pub(crate) fn still_recording(&self) -> bool {
        crate::follow_stream::hub(self.app).is_some_and(|hub| hub.is_active(self.session))
    }

    /// Tells the user the notes failed, beyond the line in Settings: they are
    /// in a meeting, counting on notes that nothing is writing.
    pub(crate) fn report_failure(&self, message: &str) {
        if worth_a_notice(self.still_recording(), self.began.elapsed()) {
            raise_notes_failed(self.app, message);
        }
    }
}

fn worth_a_notice(still_recording: bool, ran_for: Duration) -> bool {
    still_recording || ran_for >= SHORTEST_NOTED_CAPTURE
}

/// Not on the overlay, which belongs to the running meeting.
pub(crate) fn raise_notes_failed(app: &AppHandle, message: &str) {
    notices::raise_without_overlay(
        app,
        Notice::new(NoticeCode::NotesFailed, NoticeSource::Notes).with_detail(message.to_string()),
    );
}

pub(crate) const ENDED_TOO_SOON: &str =
    "The recording ended before note-taking could start, so it has no notes.";

/// Called right after a capture starts. `session` is its follow-stream
/// session; without one there's nothing for core to follow. `published` is
/// whether it was meant to have one.
pub fn on_capture_begin(app: &AppHandle, session: Option<u64>, published: bool) {
    // Meetings and Assisted notes are the two notetaking modes; dictation
    // pastes into the focused window and has no notes.
    let mode = crate::shorthand::mode::active(app);
    if !matches!(mode, Mode::Meeting | Mode::AssistedNotes) {
        return;
    }
    if crate::settings::get_settings(app).notes_target != NotesTarget::GoogleDocs {
        return;
    }
    let Some(session) = session else {
        let message = unpublished_reason(mode, published);
        log::warn!("Google Docs notes: {message}");
        return raise_notes_failed(app, &message);
    };
    let app = app.clone();
    std::thread::spawn(move || run_meeting(&app, mode, session));
}

fn run_meeting(app: &AppHandle, mode: Mode, session: u64) {
    let started = chrono::Local::now();
    let run = NotesRun::begin(app, session);
    log::info!("Google Docs notes: starting for a {mode:?} recording");
    let fail = |title: String, message: String| {
        log::warn!("Google Docs notes for {title}: {message}");
        run.report_failure(&message);
        set_last_run(app, LastRun::Failed { title, message });
    };
    let fallback_title = format!("{} {}", title_prefix(mode), started.format("%Y-%m-%d %H%M"));

    let settings = crate::settings::get_settings(app);
    let saved = super::credentials::credentials_path()
        .ok()
        .and_then(|path| super::credentials::read(&path));
    let state_path = crate::portable::app_data_dir(app)
        .ok()
        .map(|dir| rollover::state_path(&dir));
    let mut state = state_path
        .as_deref()
        .map(rollover::read)
        .unwrap_or_default();
    // Set when the continue shortcut started this meeting.
    let continuing =
        crate::shorthand::continue_notes::take_continue_request(std::time::Instant::now());
    let plan = rollover::plan(
        settings.google_docs_layout,
        settings.google_docs_rollover,
        started.date_naive(),
        continuing,
        &state,
        saved.as_ref().and_then(|c| c.folder_id.as_deref()),
    );
    let connected = saved.as_ref().is_some_and(|c| match &plan {
        Plan::ConnectedDoc => c.document_id.is_some(),
        Plan::NewMeetingDoc | Plan::NewPeriodDoc { .. } => c.folder_id.is_some(),
        Plan::TabIn(_) | Plan::Continue { .. } => true,
    });
    let Some(saved) = saved.filter(|_| connected) else {
        return fail(
            fallback_title,
            if plan.needs_folder() {
                "The meeting notes folder isn't set up. Set it up in Settings, Notes."
            } else {
                "Google Docs isn't connected. Connect it in Settings, Notes."
            }
            .into(),
        );
    };
    let agent_args = match crate::settings::get_settings(app)
        .google_notes_agent
        .capture_args()
    {
        Ok(args) => args,
        Err(message) => return fail(fallback_title, message),
    };
    let Some(engine) = engine_command() else {
        return fail(
            fallback_title,
            "The notes engine isn't installed with this build of Shorthand.".into(),
        );
    };
    let app_exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            return fail(
                fallback_title,
                format!("Couldn't find Shorthand itself: {e}"),
            )
        }
    };
    let folder = match crate::portable::app_data_dir(app) {
        Ok(dir) => dir.join(NOTES_FOLDER),
        Err(e) => {
            return fail(
                fallback_title,
                format!("Couldn't find the app data folder: {e}"),
            )
        }
    };
    if let Err(e) = std::fs::create_dir_all(&folder) {
        return fail(
            fallback_title,
            format!("Couldn't create {}: {e}", folder.display()),
        );
    }
    // Continuing runs core on the last meeting's note again, so core finds
    // the tab it made for that note and writes on in it.
    let title = crate::shorthand::continue_notes::note_title(
        &folder,
        started,
        mode,
        match &plan {
            Plan::Continue { meeting, .. } => Some(meeting.title.as_str()),
            _ => None,
        },
    );
    let note = format!("{title}.md");
    set_last_run(
        app,
        LastRun::Running {
            title: title.clone(),
        },
    );

    let folder_id = saved.folder_id.as_deref().unwrap_or_default();
    // A continued meeting's own doc already has its name; a new one is
    // named for the meeting.
    let mut own_document_name = Some(title.clone());
    let (own_document, tab_in) = match plan {
        Plan::ConnectedDoc => (None, None),
        Plan::Continue { doc, meeting } if meeting.own_document => {
            own_document_name = doc.name;
            (Some(doc.document_id), None)
        }
        Plan::Continue { doc, .. } => (None, Some(doc)),
        Plan::NewMeetingDoc => {
            match tauri::async_runtime::block_on(create_meeting_doc(app, &saved, folder_id, &title))
            {
                Ok(id) => (Some(id), None),
                Err(message) => return fail(title, message),
            }
        }
        Plan::TabIn(doc) => (None, Some(doc)),
        Plan::NewPeriodDoc { key, name } => {
            // shortcut: the new doc keeps Drive's empty first tab ahead of
            // the meetings' tabs; deleting it needs a DeleteTabRequest
            // round trip, worth adding if users find it confusing.
            match tauri::async_runtime::block_on(create_meeting_doc(app, &saved, folder_id, &name))
            {
                Ok(id) => {
                    state.period = Some(rollover::PeriodDoc {
                        key,
                        folder_id: folder_id.to_string(),
                        document_id: id.clone(),
                    });
                    let doc = KnownDoc {
                        document_id: id,
                        name: Some(name),
                    };
                    (None, Some(doc))
                }
                Err(message) => return fail(title, message),
            }
        }
    };
    // A meeting's own doc is named for the meeting; a shared doc keeps its
    // name, and the meeting goes in a new tab.
    let (shown_id, shown_name) = match (&own_document, &tab_in, saved.document_id.as_deref()) {
        (Some(id), _, _) => (Some(id.clone()), own_document_name),
        (None, Some(doc), _) => (Some(doc.document_id.clone()), doc.name.clone()),
        (None, None, Some(id)) => (
            Some(id.to_string()),
            super::connected_document_name(app, id),
        ),
        (None, None, None) => (None, None),
    };
    let shown = shown_id
        .as_deref()
        .map(|id| ShownDestination::show(app, shown_name.clone(), id));
    // What the continue shortcut goes back to next time.
    state.last_meeting = shown_id.as_ref().map(|_| rollover::LastMeeting {
        title: title.clone(),
        own_document: own_document.is_some(),
    });
    state.last = shown_id.map(|document_id| KnownDoc {
        document_id,
        name: shown_name,
    });
    if let Some(path) = &state_path {
        if let Err(e) = rollover::write(path, &state) {
            log::warn!("Google Docs notes: couldn't save which doc was used: {e}");
        }
    }
    super::notify_status_changed(app);
    log::info!(
        "Google Docs notes for {title}: doc ready after {} ms",
        (chrono::Local::now() - started).num_milliseconds()
    );

    if let Err(message) =
        crate::shorthand::continue_notes::init_note(&engine, &folder, &note, &title)
    {
        return fail(title, message);
    }

    let guidance_file = match write_guidance_file(app, &folder, &title, mode) {
        Ok(path) => path,
        Err(message) => return fail(title, message),
    };
    // Weekly docs group meetings under a tab per week. A continued meeting
    // writes on in its existing tab; the week only applies if core has to
    // make that tab again (it was deleted), so the doc keeps one shape.
    let week = (settings.google_docs_layout == super::GoogleDocsLayout::TabPerMeeting
        && settings.google_docs_rollover == rollover::GoogleDocsRollover::Weekly)
        .then(|| rollover::week_tab_title(started.date_naive()));
    if !run.still_recording() {
        return fail(title, ENDED_TOO_SOON.into());
    }
    let child = engine
        .command()
        .args(capture_args(
            &folder,
            &note,
            &app_exe,
            &agent_args,
            match (&own_document, &tab_in) {
                (Some(id), _) => Some(CoreDocument::Own(id)),
                (None, Some(doc)) => Some(CoreDocument::TabIn {
                    id: &doc.document_id,
                    week: week.as_deref(),
                }),
                (None, None) => None,
            },
            TranscriptPlan::new(&crate::settings::get_settings(app), mode),
            mode,
            guidance_file.as_deref(),
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return fail(title, format!("Couldn't start the notes engine: {e}")),
    };
    let mut tail: Vec<String> = Vec::new();
    // What the meeting is called once the engine names it; the first name
    // stays the note's file name and the key for the engine's own state.
    let mut shown_title = title.clone();
    let mut kept_transcript: Option<String> = None;
    if let Some(stderr) = child.stderr.take() {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            log::info!("[shorthand-notes] {line}");
            if let Some(path) = notes_transcript::kept_path(&line) {
                kept_transcript = Some(path.to_string());
                continue;
            }
            if let Some(name) = notes_title(&line) {
                shown_title = name.to_string();
                // Core renames the tab itself; a meeting's own doc is a Drive
                // file, which only the app may rename.
                if let Some(id) = own_document.as_deref() {
                    if let Err(message) =
                        tauri::async_runtime::block_on(rename_meeting_doc(&saved, id, name))
                    {
                        log::warn!(
                            "Google Docs notes for {title}: couldn't rename the doc: {message}"
                        );
                    } else {
                        if let Some(shown) = &shown {
                            shown.rename(name);
                        }
                        if let Some(Err(e)) = state_path
                            .as_deref()
                            .map(|path| rollover::rename_last(path, id, name))
                        {
                            log::warn!("Google Docs notes: couldn't save the doc's new name: {e}");
                        }
                    }
                }
                set_last_run(
                    app,
                    LastRun::Running {
                        title: shown_title.clone(),
                    },
                );
                continue;
            }
            tail.push(line);
            if tail.len() > 8 {
                tail.remove(0);
            }
        }
    }
    match child.wait() {
        Ok(status) if status.success() => {
            if let Some(path) = &kept_transcript {
                notes_transcript::report_kept(app, &tail, path);
            }
            set_last_run(app, LastRun::Finished { title: shown_title })
        }
        Ok(status) => fail(
            shown_title,
            notes_transcript::with_kept_transcript(
                failure_message(&tail, status.code()),
                kept_transcript.as_deref(),
            ),
        ),
        Err(e) => fail(shown_title, format!("Lost track of the notes engine: {e}")),
    }
}

async fn rename_meeting_doc(
    saved: &super::credentials::Credentials,
    document_id: &str,
    name: &str,
) -> Result<(), String> {
    let http = super::http_client()?;
    let pair = super::oauth::ClientCredentials {
        client_id: &saved.client_id,
        client_secret: &saved.client_secret,
    };
    let access_token =
        super::oauth::refresh_access_token(&http, &pair, &saved.refresh_token).await?;
    super::container_doc::rename_file(&http, &access_token, document_id, name).await
}

/// The meeting's own doc, made in the folder before core starts. Reads the
/// folder's name again on the way, so a folder renamed in Drive shows its
/// new name in settings.
async fn create_meeting_doc(
    app: &AppHandle,
    saved: &super::credentials::Credentials,
    folder_id: &str,
    title: &str,
) -> Result<String, String> {
    let http = super::http_client()?;
    let pair = super::oauth::ClientCredentials {
        client_id: &saved.client_id,
        client_secret: &saved.client_secret,
    };
    let access_token =
        super::oauth::refresh_access_token(&http, &pair, &saved.refresh_token).await?;
    let id =
        super::container_doc::create_meeting_doc(&http, &access_token, folder_id, title).await?;
    super::make_pageless_if_set(app, &http, &access_token, &id).await;
    super::remember_folder_name(app, &http, &access_token, folder_id).await;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn transcript(save: bool) -> TranscriptPlan {
        let mut settings = crate::settings::get_default_settings();
        settings.save_transcripts = save;
        TranscriptPlan::new(&settings, Mode::Meeting)
    }

    #[test]
    fn override_runs_scripts_under_node_and_binaries_directly() {
        assert_eq!(
            resolve_engine(Some("/dev/core/dist/shorthand-notes.mjs".into()), None),
            Some(EngineCommand {
                program: PathBuf::from("node"),
                leading_args: vec!["/dev/core/dist/shorthand-notes.mjs".into()],
            })
        );
        assert_eq!(
            resolve_engine(Some("/opt/shorthand-notes".into()), None),
            Some(EngineCommand {
                program: PathBuf::from("/opt/shorthand-notes"),
                leading_args: Vec::new(),
            })
        );
    }

    #[test]
    fn bundled_engine_is_found_next_to_the_app_and_only_if_present() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("shorthand");
        assert_eq!(resolve_engine(None, Some(exe.clone())), None);
        let engine = dir
            .path()
            .join(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&engine, b"").unwrap();
        assert_eq!(
            resolve_engine(Some("  ".into()), Some(exe)),
            Some(EngineCommand {
                program: engine,
                leading_args: Vec::new(),
            })
        );
    }

    #[test]
    fn titles_name_the_start_time_and_never_reuse_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let started = chrono::Local
            .with_ymd_and_hms(2026, 11, 25, 9, 30, 12)
            .unwrap();
        assert_eq!(
            unique_title(dir.path(), started, Mode::Meeting),
            "Meeting 2026-11-25 0930"
        );
        // A second start in the same minute, before the first note exists.
        assert_eq!(
            unique_title(dir.path(), started, Mode::Meeting),
            "Meeting 2026-11-25 0930 2"
        );
        // A note from before the app was last opened.
        std::fs::write(dir.path().join("Meeting 2026-11-25 0930 3.md"), "").unwrap();
        assert_eq!(
            unique_title(dir.path(), started, Mode::Meeting),
            "Meeting 2026-11-25 0930 4"
        );
    }

    #[test]
    fn failed_notes_are_reported_unless_the_capture_was_over_in_seconds() {
        let soon = Duration::from_secs(3);
        assert!(worth_a_notice(true, soon));
        assert!(!worth_a_notice(false, soon));
        assert!(worth_a_notice(false, Duration::from_secs(1800)));
    }

    #[test]
    fn a_mode_with_no_live_output_says_which_setting_to_turn_on() {
        assert!(unpublished_reason(Mode::Meeting, false).contains("off for Meeting."));
        assert!(unpublished_reason(Mode::AssistedNotes, false).contains("off for Assisted notes."));
        let strings = include_str!("../../../../src/shorthand/locales/en.json");
        for named in ["Advanced settings", "Follow live transcript output"] {
            assert!(unpublished_reason(Mode::Meeting, false).contains(&format!("\"{named}\"")));
            assert!(strings.contains(&format!(": \"{named}\"")));
        }
        // The setting is on, so sending the user to it would be no help.
        assert!(!unpublished_reason(Mode::Meeting, true).contains("Advanced"));
    }

    #[test]
    fn capture_uses_the_google_sink_and_ends_with_the_meeting() {
        let args = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &["--backend".into(), "cursor".into()],
            None,
            transcript(false),
            Mode::Meeting,
            None,
        );
        let joined = args.join(" ");
        assert!(joined.starts_with("capture --vault /notes --note Meeting.md --enhance"));
        assert!(joined.contains("--sink google --discard-transcript --shorthand"));
        assert!(joined.contains("--shorthand /app/shorthand --backend cursor"));
        assert!(joined.ends_with("--exit-after-session"));
        assert!(!joined.contains("--google-document"));
        assert!(!joined.contains("--google-transcript"));
        assert!(!joined.contains("--assisted-notes"));
    }

    #[test]
    fn assisted_notes_tells_core_and_names_the_note_for_itself() {
        let args = capture_args(
            Path::new("/notes"),
            "Notes.md",
            Path::new("/app/shorthand"),
            &[],
            None,
            transcript(false),
            Mode::AssistedNotes,
            None,
        );
        assert!(args.iter().any(|arg| arg == "--assisted-notes"));
        assert!(args.join(" ").ends_with("--exit-after-session"));
        let dir = tempfile::tempdir().unwrap();
        let started = chrono::Local
            .with_ymd_and_hms(2026, 11, 25, 9, 30, 12)
            .unwrap();
        assert_eq!(
            unique_title(dir.path(), started, Mode::AssistedNotes),
            "Notes 2026-11-25 0930"
        );
    }

    #[test]
    fn a_doc_per_meeting_hands_core_that_doc() {
        let args = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &[],
            Some(CoreDocument::Own("meeting-doc")),
            transcript(false),
            Mode::Meeting,
            None,
        );
        assert!(args.join(" ").contains(
            "--sink google --google-document=meeting-doc --discard-transcript --shorthand"
        ));
    }

    #[test]
    fn a_shared_doc_the_app_picked_gets_the_meetings_tab() {
        let args = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &[],
            Some(CoreDocument::TabIn {
                id: "daily-doc",
                week: None,
            }),
            transcript(true),
            Mode::Meeting,
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("--sink google --google-tab-in=daily-doc --google-transcript"));
        assert!(!joined.contains("--google-document"));
        // The daily doc keeps core's default "2026-11-30 - <title>" names.
        assert!(!joined.contains("--google-tab-under"));
        assert!(!joined.contains("--google-tab-title-style"));
    }

    #[test]
    fn a_weekly_doc_nests_the_meeting_under_its_week_and_names_it_by_day() {
        let args = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &[],
            Some(CoreDocument::TabIn {
                id: "weekly-doc",
                week: Some("Nov 30 – Dec 6"),
            }),
            transcript(false),
            Mode::Meeting,
            None,
        );
        // One argument each, so the week's spaces reach core intact.
        assert!(args.contains(&"--google-tab-in=weekly-doc".to_string()));
        assert!(args.contains(&"--google-tab-under=Nov 30 – Dec 6".to_string()));
        assert!(args.contains(&"--google-tab-title-style=weekday".to_string()));
    }

    #[test]
    fn saving_transcripts_puts_the_transcript_in_the_doc_too() {
        let args = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &[],
            Some(CoreDocument::Own("meeting-doc")),
            transcript(true),
            Mode::Meeting,
            None,
        );
        assert!(args
            .join(" ")
            .contains("--google-document=meeting-doc --google-transcript --shorthand"));
    }

    #[test]
    fn a_chosen_note_taking_prompt_goes_to_core_as_a_file() {
        let guidance = guidance_path(Path::new("/notes"), "Meeting 2026-11-25 0930");
        assert_eq!(
            guidance,
            Path::new("/notes").join("Meeting 2026-11-25 0930.guidance.md")
        );
        let args = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &[],
            None,
            transcript(false),
            Mode::Meeting,
            Some(guidance.as_path()),
        );
        let at = args
            .iter()
            .position(|arg| arg == "--guidance-file")
            .unwrap();
        assert_eq!(args[at + 1], guidance.to_string_lossy());
        let default = capture_args(
            Path::new("/notes"),
            "Meeting.md",
            Path::new("/app/shorthand"),
            &[],
            None,
            transcript(false),
            Mode::Meeting,
            None,
        );
        assert!(!default.iter().any(|arg| arg == "--guidance-file"));
    }

    #[test]
    fn the_engines_naming_line_gives_the_new_name() {
        assert_eq!(
            notes_title("notes-title: 2026-11-25 - Q1 pricing review"),
            Some("2026-11-25 - Q1 pricing review")
        );
        assert_eq!(notes_title("notes-title:   "), None);
        assert_eq!(notes_title("Enhancement pass 1 finished (written)."), None);
    }

    #[test]
    fn failure_message_prefers_the_engines_last_words() {
        let tail = vec![
            "first".to_string(),
            "Shorthand is not running.".into(),
            " ".into(),
        ];
        assert_eq!(failure_message(&tail, Some(1)), "Shorthand is not running.");
        assert_eq!(
            failure_message(&[], Some(3)),
            "The notes engine stopped with exit code 3."
        );
    }

    #[test]
    fn last_run_serializes_with_a_kind_tag() {
        let run = LastRun::Failed {
            title: "Meeting".into(),
            message: "boom".into(),
        };
        assert_eq!(
            serde_json::to_value(run).unwrap(),
            serde_json::json!({"kind": "failed", "title": "Meeting", "message": "boom"})
        );
    }

    #[cfg(windows)]
    #[test]
    fn expand_env_vars_replaces_known_vars_and_leaves_unknown_ones() {
        std::env::set_var("TESTVAR_EXPAND", "hello");
        assert_eq!(expand_env_vars("%TESTVAR_EXPAND%\\sub"), "hello\\sub");
        assert_eq!(
            expand_env_vars("%TESTVAR_EXPAND%\\a;%TESTVAR_EXPAND%\\b"),
            "hello\\a;hello\\b"
        );
        assert_eq!(expand_env_vars("%MISSING_VAR%"), "%MISSING_VAR%");
        // Unclosed percent sign passes through.
        assert_eq!(expand_env_vars("C:\\%foo"), "C:\\%foo");
        std::env::remove_var("TESTVAR_EXPAND");
    }
}
