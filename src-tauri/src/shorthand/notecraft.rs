//! Fork-only "Notes" target: NoteCraft (AlienTechSoftware/notecraft), a
//! OneNote-style notebook app. Each meeting fills a new page in a NoteCraft
//! notebook as it goes, the way the Google Docs target fills a new tab.
//!
//! The app only starts things. When a meeting begins with NoteCraft as the
//! target, it runs shorthand-core's `capture --sink notecraft`, and core
//! starts NoteCraft's own MCP server headless (`notecraft-cli mcp`) and
//! writes the page through NoteCraft's engine commands. NoteCraft's window
//! does not need to be open; when it is, it shows the page filling in.
//!
//! Pages go in the "Meetings" section of a "Shorthand" notebook unless the
//! user names a section. With weekly sections on, each week gets its own
//! section ("Dec 21 – Dec 27") in the Shorthand notebook, or in the notebook
//! or section group the user names, the way the Google Docs weekly doc gets
//! a tab per week, and pages are named "Mon 12-21 - <title>".
//!
//! The continue shortcut (`rollover::CONTINUE_BINDING_ID`) works here too:
//! it starts a meeting that runs core again on the last meeting's note, and
//! core keeps writing the page it made for that note. The notebooks folder is NoteCraft's own setting
//! unless the user picks another. Core needs a markdown note to anchor a
//! capture, so each meeting also gets one in `<app data>/notecraft-notes/`,
//! as the Google Docs target does.

use serde::{Deserialize, Serialize};
use specta::Type;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};

use crate::shorthand::google::runner::{self as google_runner, LastRun};
use crate::shorthand::google::NotesTarget;
use crate::shorthand::mode::Mode;

const NOTES_FOLDER: &str = "notecraft-notes";
const CLI_NAME: &str = "notecraft-cli";

/// Emitted whenever anything `get_notecraft_status` reports may have
/// changed, so the settings page can refresh.
pub const STATUS_EVENT: &str = "notecraft-status-changed";

/// Where NoteCraft notes go and which NoteCraft runs. Every field is
/// optional: left blank, NoteCraft's own notebooks folder, the
/// Shorthand / Meetings section and the installed `notecraft-cli` are used.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, Type)]
pub struct NoteCraftSettings {
    /// The notebooks folder NoteCraft's server opens.
    #[serde(default)]
    pub notebooks_folder: Option<String>,
    /// The section new meeting pages go in, by its titles such as
    /// `Work/Meetings` or by its NoteCraft path.
    #[serde(default)]
    pub section: Option<String>,
    /// A section per week, holding that week's meeting pages. With it on,
    /// `section` names the notebook or section group the weeks go in.
    #[serde(default)]
    pub weekly_sections: bool,
    /// Advanced: where `notecraft-cli` is, when it isn't found by itself.
    #[serde(default)]
    pub cli_path: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct NoteCraftStatus {
    /// The `notecraft-cli` meetings will run, when one was found.
    pub cli_path: Option<String>,
    /// The notes engine (shorthand-core) was found next to the app.
    pub engine_found: bool,
    pub last_run: Option<LastRun>,
}

static LAST_RUN: Mutex<Option<LastRun>> = Mutex::new(None);

fn set_last_run(app: &AppHandle, run: LastRun) {
    if let Ok(mut slot) = LAST_RUN.lock() {
        *slot = Some(run);
    }
    let _ = app.emit(STATUS_EVENT, ());
}

fn current_status(app: &AppHandle) -> NoteCraftStatus {
    let settings = crate::settings::get_settings(app);
    NoteCraftStatus {
        cli_path: find_cli(settings.notecraft.cli_path.as_deref())
            .map(|path| path.to_string_lossy().into_owned()),
        engine_found: google_runner::engine_command().is_some(),
        last_run: LAST_RUN.lock().ok().and_then(|run| run.clone()),
    }
}

#[tauri::command]
#[specta::specta]
pub fn get_notecraft_status(app: AppHandle) -> NoteCraftStatus {
    current_status(&app)
}

/// Saved whole: the rows edit one field at a time, and blank means "the
/// default", so a cleared field is saved as none.
#[tauri::command]
#[specta::specta]
pub fn change_notecraft_settings(
    app: AppHandle,
    notecraft: NoteCraftSettings,
) -> Result<NoteCraftStatus, String> {
    let blank_to_none = |value: Option<String>| {
        value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let mut settings = crate::settings::get_settings(&app);
    settings.notecraft = NoteCraftSettings {
        notebooks_folder: blank_to_none(notecraft.notebooks_folder),
        section: blank_to_none(notecraft.section),
        weekly_sections: notecraft.weekly_sections,
        cli_path: blank_to_none(notecraft.cli_path),
    };
    let saved = settings.notecraft.clone();
    crate::settings::write_settings(&app, settings);
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({ "setting": "notecraft", "value": saved }),
    );
    let _ = app.emit(STATUS_EVENT, ());
    Ok(current_status(&app))
}

/// The `notecraft-cli` to run: the one the user chose, then `NOTECRAFT_CLI`,
/// then the first found on the PATH or where NoteCraft's installers put it.
/// A GUI app's PATH is often short (macOS gives apps a bare one), so the
/// install locations are looked at too.
fn find_cli(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(path) = configured.map(str::trim).filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    if let Some(path) = std::env::var_os("NOTECRAFT_CLI").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let file_name = format!("{CLI_NAME}{}", std::env::consts::EXE_SUFFIX);
    candidate_dirs()
        .into_iter()
        .map(|dir| dir.join(&file_name))
        .find(|path| path.is_file())
}

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if let Some(home) = &home {
        // `cargo install --path apps/notecraft-cli`, for anyone who built it.
        dirs.push(home.join(".cargo").join("bin"));
    }
    if cfg!(target_os = "macos") {
        // The CLI ships inside the app bundle.
        dirs.push(PathBuf::from("/Applications/NoteCraft.app/Contents/MacOS"));
        if let Some(home) = &home {
            dirs.push(home.join("Applications/NoteCraft.app/Contents/MacOS"));
        }
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    } else if cfg!(windows) {
        // The MSI installs both programs in Program Files\NoteCraft.
        for var in ["ProgramW6432", "ProgramFiles"] {
            if let Some(dir) = std::env::var_os(var) {
                dirs.push(PathBuf::from(dir).join("NoteCraft"));
            }
        }
    } else {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

/// Called right after a capture starts, beside the Google Docs runner's
/// hook. `published` is whether that capture reaches follow-stream
/// followers; without it there's nothing for core to follow.
pub fn on_capture_begin(app: &AppHandle, published: bool) {
    let mode = crate::shorthand::mode::active(app);
    if !published || !matches!(mode, Mode::Meeting | Mode::AssistedNotes) {
        return;
    }
    if crate::settings::get_settings(app).notes_target != NotesTarget::NoteCraft {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || run_meeting(&app, mode));
}

struct CaptureOptions<'a> {
    folder: &'a Path,
    note: &'a str,
    app_exe: &'a Path,
    cli: &'a Path,
    notecraft: &'a NoteCraftSettings,
    agent_args: &'a [String],
    /// This week's section title, with weekly sections on.
    week: Option<&'a str>,
    save_transcript: bool,
    mode: Mode,
    guidance_file: Option<&'a Path>,
}

fn capture_args(options: &CaptureOptions) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "capture".into(),
        "--vault".into(),
        options.folder.to_string_lossy().into_owned(),
        "--note".into(),
        options.note.into(),
        "--enhance".into(),
        "--sink".into(),
        "notecraft".into(),
        // `--flag=value`, so a value starting with "--" is never read as a flag.
        format!("--notecraft-cli={}", options.cli.to_string_lossy()),
    ];
    if let Some(folder) = &options.notecraft.notebooks_folder {
        args.push(format!("--notecraft-notebooks={folder}"));
    }
    if let Some(section) = &options.notecraft.section {
        args.push(format!("--notecraft-section={section}"));
    }
    if let Some(week) = options.week {
        args.push(format!("--notecraft-week={week}"));
    }
    // Meeting mode's "Save transcripts" setting: the transcript also goes in
    // NoteCraft, as a "Transcript" page under the meeting's page.
    if options.save_transcript {
        args.push("--notecraft-transcript".into());
    }
    if options.mode == Mode::AssistedNotes {
        args.push("--assisted-notes".into());
    }
    if let Some(path) = options.guidance_file {
        args.push("--guidance-file".into());
        args.push(path.to_string_lossy().into_owned());
    }
    args.push("--shorthand".into());
    args.push(options.app_exe.to_string_lossy().into_owned());
    args.extend(options.agent_args.iter().cloned());
    args.push("--exit-after-session".into());
    args
}

const LAST_MEETING_FILE: &str = "notecraft-last-meeting.json";

/// The last meeting's note, so the continue shortcut can pick its page up
/// again. Kept in the app's data folder, beside the Google Docs one.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct LastMeeting {
    /// The note's title, which is also its file name without `.md`.
    title: String,
}

fn last_meeting_path(app: &AppHandle) -> Option<PathBuf> {
    crate::portable::app_data_dir(app)
        .ok()
        .map(|dir| dir.join(LAST_MEETING_FILE))
}

/// A missing or unreadable file is no last meeting: continuing then starts
/// a new page.
fn read_last_meeting(path: &Path) -> Option<LastMeeting> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn write_last_meeting(path: &Path, meeting: &LastMeeting) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        serde_json::to_vec_pretty(meeting).map_err(std::io::Error::other)?,
    )
}

/// Whether the continue shortcut has a NoteCraft meeting to go back to.
pub fn has_last_meeting(app: &AppHandle) -> bool {
    last_meeting_path(app)
        .and_then(|path| read_last_meeting(&path))
        .is_some()
}

/// The note this meeting writes: the last meeting's when the continue
/// shortcut started it and that note is still there, else a new one.
fn meeting_title(
    folder: &Path,
    started: chrono::DateTime<chrono::Local>,
    mode: Mode,
    continuing: Option<&LastMeeting>,
) -> String {
    match continuing {
        Some(last) if folder.join(format!("{}.md", last.title)).is_file() => last.title.clone(),
        _ => google_runner::unique_title(folder, started, mode),
    }
}

fn run_meeting(app: &AppHandle, mode: Mode) {
    let started = chrono::Local::now();
    log::info!("NoteCraft notes: starting for a {mode:?} recording");
    let fail = |title: String, message: String| {
        log::warn!("NoteCraft notes for {title}: {message}");
        set_last_run(app, LastRun::Failed { title, message });
    };
    let fallback_title = format!(
        "{} {}",
        google_runner::title_prefix(mode),
        started.format("%Y-%m-%d %H%M")
    );

    let settings = crate::settings::get_settings(app);
    // Set when the continue shortcut started this meeting.
    let continuing =
        crate::shorthand::google::rollover::take_continue_request(std::time::Instant::now());
    let last_path = last_meeting_path(app);
    let last = continuing
        .then(|| last_path.as_deref().and_then(read_last_meeting))
        .flatten();
    let agent_args = match settings.google_notes_agent.capture_args() {
        Ok(args) => args,
        Err(message) => return fail(fallback_title, message),
    };
    let Some(engine) = google_runner::engine_command() else {
        return fail(
            fallback_title,
            "The notes engine isn't installed with this build of Shorthand.".into(),
        );
    };
    let Some(cli) = find_cli(settings.notecraft.cli_path.as_deref()) else {
        return fail(
            fallback_title,
            "NoteCraft's notecraft-cli wasn't found. Install NoteCraft, or choose notecraft-cli in Settings, Notes.".into(),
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
    // the page it made for that note and writes on in it.
    let title = meeting_title(&folder, started, mode, last.as_ref());
    let note = format!("{title}.md");
    set_last_run(
        app,
        LastRun::Running {
            title: title.clone(),
        },
    );
    if let Some(path) = &last_path {
        if let Err(e) = write_last_meeting(
            path,
            &LastMeeting {
                title: title.clone(),
            },
        ) {
            log::warn!("NoteCraft notes: couldn't save which meeting this was: {e}");
        }
    }

    // A continued meeting's note is already there, and init-note refuses to
    // overwrite a note.
    let init = (!folder.join(&note).exists()).then(|| {
        engine
            .command()
            .args(["init-note", "--vault"])
            .arg(&folder)
            .args(["--note", note.as_str(), "--title", title.as_str()])
            .stdin(Stdio::null())
            .output()
    });
    match init {
        None => {}
        Some(Ok(output)) if output.status.success() => {}
        Some(Ok(output)) => {
            let stderr: Vec<String> = String::from_utf8_lossy(&output.stderr)
                .lines()
                .map(String::from)
                .collect();
            return fail(
                title,
                google_runner::failure_message(&stderr, output.status.code()),
            );
        }
        Some(Err(e)) => return fail(title, format!("Couldn't start the notes engine: {e}")),
    }

    let guidance_file = match google_runner::write_guidance_file(app, &folder, &title, mode) {
        Ok(path) => path,
        Err(message) => return fail(title, message),
    };
    // The week only places a page core has to make: a continued meeting
    // keeps its page, in whichever week that is.
    let week = settings
        .notecraft
        .weekly_sections
        .then(|| crate::shorthand::google::rollover::week_tab_title(started.date_naive()));
    let child = engine
        .command()
        .args(capture_args(&CaptureOptions {
            folder: &folder,
            note: &note,
            app_exe: &app_exe,
            cli: &cli,
            notecraft: &settings.notecraft,
            agent_args: &agent_args,
            week: week.as_deref(),
            save_transcript: settings.save_transcripts,
            mode,
            guidance_file: guidance_file.as_deref(),
        }))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return fail(title, format!("Couldn't start the notes engine: {e}")),
    };
    let mut tail: Vec<String> = Vec::new();
    // Core renames the page itself when the agent names the meeting; the
    // settings page shows the new name.
    let mut shown_title = title.clone();
    if let Some(stderr) = child.stderr.take() {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            log::info!("[shorthand-notes] {line}");
            if let Some(name) = google_runner::notes_title(&line) {
                shown_title = name.to_string();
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
            set_last_run(app, LastRun::Finished { title: shown_title })
        }
        Ok(status) => fail(
            shown_title,
            google_runner::failure_message(&tail, status.code()),
        ),
        Err(e) => fail(shown_title, format!("Lost track of the notes engine: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(notecraft: &NoteCraftSettings, save_transcript: bool, mode: Mode) -> Vec<String> {
        capture_args(&CaptureOptions {
            folder: Path::new("/data/notecraft-notes"),
            note: "Meeting 2026-12-11 0900.md",
            app_exe: Path::new("/Applications/Shorthand.app/Contents/MacOS/shorthand"),
            cli: Path::new("/usr/bin/notecraft-cli"),
            notecraft,
            agent_args: &["--backend".into(), "claude".into()],
            week: None,
            save_transcript,
            mode,
            guidance_file: None,
        })
    }

    #[test]
    fn a_meeting_runs_core_with_the_notecraft_sink_and_the_cli_it_found() {
        assert_eq!(
            args(&NoteCraftSettings::default(), false, Mode::Meeting),
            [
                "capture",
                "--vault",
                "/data/notecraft-notes",
                "--note",
                "Meeting 2026-12-11 0900.md",
                "--enhance",
                "--sink",
                "notecraft",
                "--notecraft-cli=/usr/bin/notecraft-cli",
                "--shorthand",
                "/Applications/Shorthand.app/Contents/MacOS/shorthand",
                "--backend",
                "claude",
                "--exit-after-session",
            ]
        );
    }

    #[test]
    fn the_chosen_folder_section_and_transcript_are_passed_on() {
        let notecraft = NoteCraftSettings {
            notebooks_folder: Some("/Users/me/Notebooks".into()),
            section: Some("Work/Meetings".into()),
            weekly_sections: false,
            cli_path: None,
        };
        let args = args(&notecraft, true, Mode::AssistedNotes);
        assert!(args.contains(&"--notecraft-notebooks=/Users/me/Notebooks".to_string()));
        assert!(args.contains(&"--notecraft-section=Work/Meetings".to_string()));
        assert!(args.contains(&"--notecraft-transcript".to_string()));
        assert!(args.contains(&"--assisted-notes".to_string()));
    }

    #[test]
    fn weekly_sections_pass_the_week_on() {
        let notecraft = NoteCraftSettings {
            section: Some("Work".into()),
            weekly_sections: true,
            ..NoteCraftSettings::default()
        };
        let args = capture_args(&CaptureOptions {
            folder: Path::new("/data/notecraft-notes"),
            note: "Meeting 2026-12-22 0900.md",
            app_exe: Path::new("/usr/bin/shorthand"),
            cli: Path::new("/usr/bin/notecraft-cli"),
            notecraft: &notecraft,
            agent_args: &[],
            week: Some("Dec 21 – Dec 27"),
            save_transcript: false,
            mode: Mode::Meeting,
            guidance_file: None,
        });
        assert!(args.contains(&"--notecraft-section=Work".to_string()));
        assert!(args.contains(&"--notecraft-week=Dec 21 – Dec 27".to_string()));
        assert_eq!(
            args.iter()
                .filter(|a| a.starts_with("--notecraft-week"))
                .count(),
            1
        );
    }

    #[test]
    fn continuing_reuses_the_last_note_while_it_is_there() {
        let dir = std::env::temp_dir().join(format!("notecraft-continue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let started = chrono::Local::now();
        let last = LastMeeting {
            title: "Meeting 2026-12-21 0900".into(),
        };
        // The note is gone: a new meeting.
        assert_ne!(
            meeting_title(&dir, started, Mode::Meeting, Some(&last)),
            last.title
        );
        std::fs::write(dir.join("Meeting 2026-12-21 0900.md"), "").unwrap();
        assert_eq!(
            meeting_title(&dir, started, Mode::Meeting, Some(&last)),
            last.title
        );
        // Not continuing: always a new note.
        assert_ne!(
            meeting_title(&dir, started, Mode::Meeting, None),
            last.title
        );

        let path = dir.join(LAST_MEETING_FILE);
        assert_eq!(read_last_meeting(&path), None);
        write_last_meeting(&path, &last).unwrap();
        assert_eq!(read_last_meeting(&path), Some(last));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_chosen_cli_is_used_only_when_it_exists() {
        let dir = std::env::temp_dir().join(format!("notecraft-cli-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cli = dir.join("notecraft-cli");
        std::fs::write(&cli, "").unwrap();
        assert_eq!(find_cli(Some(cli.to_str().unwrap())), Some(cli.clone()));
        assert_eq!(find_cli(Some(dir.join("missing").to_str().unwrap())), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_saved_before_notecraft_existed_read_as_defaults() {
        let parsed: NoteCraftSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, NoteCraftSettings::default());
    }
}
