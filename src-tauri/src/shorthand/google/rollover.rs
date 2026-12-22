//! Which Google Doc a meeting's notes go to, beyond the layout alone:
//!
//! - **Rollover** ("a tab per meeting" only): with `Daily` or `Weekly`, the
//!   app keeps one doc per local day or ISO week (Monday start) in the
//!   meeting notes folder, and each meeting gets a new tab in it. `Never`
//!   keeps every meeting in the one connected doc, as before.
//! - **Continue**: with nothing recording, the `continue_notes_doc` shortcut
//!   starts a meeting that picks up the last meeting's notes where they are,
//!   whatever the layout and rollover say now. In "a tab per meeting" that is
//!   the last meeting's tab; in "a doc per meeting" it is the last meeting's
//!   own doc. The app runs core again on the last meeting's note with the same
//!   doc, and core keeps writing the tab it made for that note (its capture
//!   state is keyed by the note). During a capture it only says "Already
//!   taking notes".
//!
//! The period and the last doc are kept in the app's data folder, not in
//! `google-credentials.json`, whose bytes are a contract with core.

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::GoogleDocsLayout;

const FILE_NAME: &str = "google-docs-rollover.json";

/// When "a tab per meeting" starts a new doc.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default, Type)]
#[serde(rename_all = "snake_case")]
pub enum GoogleDocsRollover {
    /// One long-running doc: the connected one. The only behaviour before
    /// this setting, so existing installs keep it.
    #[default]
    Never,
    Daily,
    Weekly,
}

/// The period a meeting on `date` (a local date) belongs to: its key, which
/// changes exactly when a new doc should start, and the new doc's name.
pub fn period(rollover: GoogleDocsRollover, date: NaiveDate) -> Option<(String, String)> {
    match rollover {
        GoogleDocsRollover::Never => None,
        GoogleDocsRollover::Daily => {
            let day = date.format("%Y-%m-%d");
            Some((format!("day:{day}"), format!("Shorthand Notes {day}")))
        }
        GoogleDocsRollover::Weekly => {
            let week = date.iso_week();
            let monday = NaiveDate::from_isoywd_opt(week.year(), week.week(), chrono::Weekday::Mon)
                .unwrap_or(date);
            Some((
                format!("week:{}-W{:02}", week.year(), week.week()),
                format!("Shorthand Notes week of {}", monday.format("%Y-%m-%d")),
            ))
        }
    }
}

/// The weekly doc's top-level tab for the week `date` falls in, Monday to
/// Sunday: "Nov 30 – Dec 6". Each meeting is a child tab under it, named by
/// core as "Mon 11-30 - <title>" (`--google-tab-title-style weekday`).
pub fn week_tab_title(date: NaiveDate) -> String {
    let monday = date - chrono::Duration::days(i64::from(date.weekday().num_days_from_monday()));
    let sunday = monday + chrono::Duration::days(6);
    format!("{} – {}", monday.format("%b %-d"), sunday.format("%b %-d"))
}

/// A doc the app wrote meetings into, with the name shown for it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct KnownDoc {
    pub document_id: String,
    pub name: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct RolloverState {
    /// The current period's doc. Only reused for the same key and folder,
    /// so a changed setting or a new folder starts a new doc.
    pub period: Option<PeriodDoc>,
    /// The doc the last meeting's notes went into.
    pub last: Option<KnownDoc>,
    /// The last meeting itself, so continuing writes on in its tab or doc.
    /// Absent in state saved before it existed; continuing then adds a tab
    /// to `last`, as it used to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_meeting: Option<LastMeeting>,
}

/// What core needs to pick the last meeting's notes up again.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct LastMeeting {
    /// The note's title, which is also its file name without `.md`.
    pub title: String,
    /// Whether the meeting had a doc of its own (`--google-document`)
    /// rather than a tab in a shared doc (`--google-tab-in`).
    pub own_document: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PeriodDoc {
    pub key: String,
    pub folder_id: String,
    pub document_id: String,
}

impl RolloverState {
    pub fn period_doc(&self, key: &str, folder_id: &str) -> Option<&str> {
        self.period
            .as_ref()
            .filter(|p| p.key == key && p.folder_id == folder_id)
            .map(|p| p.document_id.as_str())
    }
}

pub fn state_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(FILE_NAME)
}

/// A missing or unreadable file is no state: the worst case is one new doc.
pub fn read(path: &Path) -> RolloverState {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn write(path: &Path, state: &RolloverState) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?;
    std::fs::write(path, bytes)
}

/// Where the next meeting's notes go, decided before anything is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// A new tab in the connected doc (core's default, no flag).
    ConnectedDoc,
    /// A new doc for this meeting alone in the folder (`--google-document`).
    NewMeetingDoc,
    /// A new tab in a doc the app already has (`--google-tab-in`).
    TabIn(KnownDoc),
    /// A new tab in this period's doc, made first in the folder under
    /// `name` (`--google-tab-in`).
    NewPeriodDoc { key: String, name: String },
    /// The last meeting's notes again: its note, in its tab or its own doc.
    Continue { doc: KnownDoc, meeting: LastMeeting },
}

impl Plan {
    /// Whether this plan needs the meeting notes folder.
    pub fn needs_folder(&self) -> bool {
        matches!(self, Plan::NewMeetingDoc | Plan::NewPeriodDoc { .. })
    }
}

/// Continue wins over everything; then the layout; then the rollover.
pub fn plan(
    layout: GoogleDocsLayout,
    rollover: GoogleDocsRollover,
    date: NaiveDate,
    continuing: bool,
    state: &RolloverState,
    folder_id: Option<&str>,
) -> Plan {
    if continuing {
        match (&state.last, &state.last_meeting) {
            (Some(doc), Some(meeting)) => {
                return Plan::Continue {
                    doc: doc.clone(),
                    meeting: meeting.clone(),
                }
            }
            (Some(doc), None) => return Plan::TabIn(doc.clone()),
            (None, _) => {}
        }
    }
    if layout == GoogleDocsLayout::DocPerMeeting {
        return Plan::NewMeetingDoc;
    }
    let Some((key, name)) = period(rollover, date) else {
        return Plan::ConnectedDoc;
    };
    match folder_id.and_then(|folder| state.period_doc(&key, folder)) {
        Some(id) => Plan::TabIn(KnownDoc {
            document_id: id.to_string(),
            name: Some(name),
        }),
        None => Plan::NewPeriodDoc { key, name },
    }
}

/// The "continue notes in the last meeting doc" shortcut's binding id.
pub const CONTINUE_BINDING_ID: &str = "continue_notes_doc";

/// Registered only while Google Docs or NoteCraft is the notes target: it
/// does nothing for Obsidian, and a global shortcut that does nothing still
/// takes the combo from every other app.
pub fn continue_binding_active(settings: &crate::settings::AppSettings) -> bool {
    matches!(
        settings.notes_target,
        super::NotesTarget::GoogleDocs | super::NotesTarget::NoteCraft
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
    let has_last = match crate::settings::get_settings(app).notes_target {
        super::NotesTarget::NoteCraft => crate::shorthand::notecraft::has_last_meeting(app),
        _ => crate::portable::app_data_dir(app)
            .ok()
            .is_some_and(|dir| read(&state_path(&dir)).last.is_some()),
    };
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

/// Whether the meeting starting now was started by the shortcut to continue.
pub fn take_continue_request(now: Instant) -> bool {
    let requested = CONTINUE_REQUESTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    requested.is_some_and(|at| now.saturating_duration_since(at) <= CONTINUE_REQUEST_TTL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone, Utc};

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn never_has_no_period() {
        assert_eq!(period(GoogleDocsRollover::Never, date(2026, 11, 30)), None);
    }

    #[test]
    fn daily_changes_at_midnight() {
        let (a, name) = period(GoogleDocsRollover::Daily, date(2026, 11, 30)).unwrap();
        let (b, _) = period(GoogleDocsRollover::Daily, date(2026, 12, 1)).unwrap();
        assert_eq!(a, "day:2026-11-30");
        assert_eq!(name, "Shorthand Notes 2026-11-30");
        assert_ne!(a, b);
    }

    #[test]
    fn weekly_runs_monday_to_sunday() {
        // 2026-11-30 is a Monday; 2026-12-06 the Sunday after.
        let monday = period(GoogleDocsRollover::Weekly, date(2026, 11, 30)).unwrap();
        let sunday = period(GoogleDocsRollover::Weekly, date(2026, 12, 6)).unwrap();
        let next_monday = period(GoogleDocsRollover::Weekly, date(2026, 12, 7)).unwrap();
        let previous_sunday = period(GoogleDocsRollover::Weekly, date(2026, 11, 29)).unwrap();
        assert_eq!(monday, sunday);
        assert_eq!(monday.1, "Shorthand Notes week of 2026-11-30");
        assert_ne!(sunday.0, next_monday.0);
        assert_ne!(monday.0, previous_sunday.0);
    }

    #[test]
    fn weekly_keys_by_iso_year_across_new_year() {
        // 2027-01-01 is a Friday in ISO week 2026-W53, with 2026-12-28.
        let before = period(GoogleDocsRollover::Weekly, date(2026, 12, 28)).unwrap();
        let after = period(GoogleDocsRollover::Weekly, date(2027, 1, 1)).unwrap();
        assert_eq!(before, after);
        assert_eq!(before.0, "week:2026-W53");
        assert_eq!(before.1, "Shorthand Notes week of 2026-12-28");
    }

    #[test]
    fn the_local_date_decides_the_period_not_utc() {
        // 01:30 UTC on Dec 1 is still Nov 30 in New York (UTC-5): the
        // runner passes `Local::now().date_naive()`, so the doc follows the
        // user's own calendar.
        let instant = Utc.with_ymd_and_hms(2026, 12, 1, 1, 30, 0).unwrap();
        let new_york = FixedOffset::west_opt(5 * 3600).unwrap();
        let tokyo = FixedOffset::east_opt(9 * 3600).unwrap();
        let ny = period(
            GoogleDocsRollover::Daily,
            instant.with_timezone(&new_york).date_naive(),
        );
        let tk = period(
            GoogleDocsRollover::Daily,
            instant.with_timezone(&tokyo).date_naive(),
        );
        assert_eq!(ny.unwrap().0, "day:2026-11-30");
        assert_eq!(tk.unwrap().0, "day:2026-12-01");
        // And a week boundary: Sunday evening in New York is Monday in UTC.
        let sunday_night = Utc.with_ymd_and_hms(2026, 12, 7, 2, 0, 0).unwrap();
        let ny_week = period(
            GoogleDocsRollover::Weekly,
            sunday_night.with_timezone(&new_york).date_naive(),
        );
        assert_eq!(ny_week.unwrap().0, "week:2026-W49");
    }

    #[test]
    fn the_week_tab_runs_monday_to_sunday_across_months_and_years() {
        // Monday, mid-week and Sunday of the same week share one title.
        for day in [date(2026, 11, 30), date(2026, 12, 3), date(2026, 12, 6)] {
            assert_eq!(week_tab_title(day), "Nov 30 – Dec 6");
        }
        assert_eq!(week_tab_title(date(2026, 12, 7)), "Dec 7 – Dec 13");
        assert_eq!(week_tab_title(date(2026, 11, 29)), "Nov 23 – Nov 29");
        assert_eq!(week_tab_title(date(2027, 1, 1)), "Dec 28 – Jan 3");
    }

    fn state_with(period: Option<PeriodDoc>, last: Option<&str>) -> RolloverState {
        RolloverState {
            period,
            last: last.map(|id| KnownDoc {
                document_id: id.into(),
                name: Some("Last".into()),
            }),
            last_meeting: None,
        }
    }

    fn last_meeting(own_document: bool) -> LastMeeting {
        LastMeeting {
            title: "Meeting 2026-11-30 0900".into(),
            own_document,
        }
    }

    #[test]
    fn tab_per_meeting_never_keeps_the_connected_doc() {
        let plan = plan(
            GoogleDocsLayout::TabPerMeeting,
            GoogleDocsRollover::Never,
            date(2026, 11, 30),
            false,
            &RolloverState::default(),
            Some("folder"),
        );
        assert_eq!(plan, Plan::ConnectedDoc);
        assert!(!plan.needs_folder());
    }

    #[test]
    fn daily_makes_a_doc_then_reuses_it_the_same_day_only() {
        let today = date(2026, 11, 30);
        let first = plan(
            GoogleDocsLayout::TabPerMeeting,
            GoogleDocsRollover::Daily,
            today,
            false,
            &RolloverState::default(),
            Some("folder"),
        );
        assert_eq!(
            first,
            Plan::NewPeriodDoc {
                key: "day:2026-11-30".into(),
                name: "Shorthand Notes 2026-11-30".into()
            }
        );
        assert!(first.needs_folder());
        let state = state_with(
            Some(PeriodDoc {
                key: "day:2026-11-30".into(),
                folder_id: "folder".into(),
                document_id: "today-doc".into(),
            }),
            None,
        );
        let again = plan(
            GoogleDocsLayout::TabPerMeeting,
            GoogleDocsRollover::Daily,
            today,
            false,
            &state,
            Some("folder"),
        );
        assert!(matches!(again, Plan::TabIn(ref d) if d.document_id == "today-doc"));
        let tomorrow = plan(
            GoogleDocsLayout::TabPerMeeting,
            GoogleDocsRollover::Daily,
            date(2026, 12, 1),
            false,
            &state,
            Some("folder"),
        );
        assert!(matches!(tomorrow, Plan::NewPeriodDoc { .. }));
        // A new folder (reconnected account) starts a new doc too.
        let other_folder = plan(
            GoogleDocsLayout::TabPerMeeting,
            GoogleDocsRollover::Daily,
            today,
            false,
            &state,
            Some("other"),
        );
        assert!(matches!(other_folder, Plan::NewPeriodDoc { .. }));
    }

    #[test]
    fn doc_per_meeting_ignores_rollover() {
        let plan = plan(
            GoogleDocsLayout::DocPerMeeting,
            GoogleDocsRollover::Weekly,
            date(2026, 11, 30),
            false,
            &RolloverState::default(),
            Some("folder"),
        );
        assert_eq!(plan, Plan::NewMeetingDoc);
    }

    #[test]
    fn continuing_in_a_tab_per_meeting_goes_back_to_the_last_meetings_tab() {
        let mut state = state_with(None, Some("week-doc"));
        state.last_meeting = Some(last_meeting(false));
        // Whatever the rollover says now, even across a new day or week.
        for rollover in [
            GoogleDocsRollover::Never,
            GoogleDocsRollover::Daily,
            GoogleDocsRollover::Weekly,
        ] {
            let plan = plan(
                GoogleDocsLayout::TabPerMeeting,
                rollover,
                date(2026, 12, 7),
                true,
                &state,
                Some("f"),
            );
            assert_eq!(
                plan,
                Plan::Continue {
                    doc: state.last.clone().unwrap(),
                    meeting: last_meeting(false),
                },
                "{rollover:?}"
            );
            assert!(!plan.needs_folder());
        }
    }

    #[test]
    fn continuing_in_a_doc_per_meeting_goes_back_to_the_last_meetings_doc() {
        let mut state = state_with(None, Some("meeting-doc"));
        state.last_meeting = Some(last_meeting(true));
        let plan = plan(
            GoogleDocsLayout::DocPerMeeting,
            GoogleDocsRollover::Never,
            date(2026, 12, 1),
            true,
            &state,
            Some("f"),
        );
        assert_eq!(
            plan,
            Plan::Continue {
                doc: state.last.clone().unwrap(),
                meeting: last_meeting(true),
            }
        );
        assert!(!plan.needs_folder());
    }

    #[test]
    fn an_ordinary_meeting_ignores_the_last_meeting() {
        let mut state = state_with(None, Some("meeting-doc"));
        state.last_meeting = Some(last_meeting(true));
        let plan = plan(
            GoogleDocsLayout::DocPerMeeting,
            GoogleDocsRollover::Never,
            date(2026, 12, 1),
            false,
            &state,
            Some("f"),
        );
        assert_eq!(plan, Plan::NewMeetingDoc);
    }

    #[test]
    fn continuing_from_state_saved_before_last_meeting_adds_a_tab_to_the_last_doc() {
        let state = state_with(None, Some("last-doc"));
        for (layout, rollover) in [
            (GoogleDocsLayout::DocPerMeeting, GoogleDocsRollover::Never),
            (GoogleDocsLayout::TabPerMeeting, GoogleDocsRollover::Daily),
            (GoogleDocsLayout::TabPerMeeting, GoogleDocsRollover::Never),
        ] {
            let plan = plan(layout, rollover, date(2026, 12, 1), true, &state, Some("f"));
            assert!(
                matches!(plan, Plan::TabIn(ref d) if d.document_id == "last-doc"),
                "{layout:?} {rollover:?}: {plan:?}"
            );
            assert!(!plan.needs_folder());
        }
    }

    #[test]
    fn continuing_with_no_last_doc_falls_back_to_the_layout() {
        let plan = plan(
            GoogleDocsLayout::DocPerMeeting,
            GoogleDocsRollover::Never,
            date(2026, 11, 30),
            true,
            &RolloverState::default(),
            Some("folder"),
        );
        assert_eq!(plan, Plan::NewMeetingDoc);
    }

    #[test]
    fn state_round_trips_and_a_bad_file_is_no_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        assert_eq!(read(&path), RolloverState::default());
        let state = state_with(
            Some(PeriodDoc {
                key: "week:2026-W49".into(),
                folder_id: "f".into(),
                document_id: "d".into(),
            }),
            Some("d"),
        );
        write(&path, &state).unwrap();
        assert_eq!(read(&path), state);
        let state = RolloverState {
            last_meeting: Some(last_meeting(true)),
            ..state
        };
        write(&path, &state).unwrap();
        assert_eq!(read(&path), state);
        // A file from before `last_meeting` still reads.
        std::fs::write(
            &path,
            br#"{"period":null,"last":{"document_id":"d","name":null}}"#,
        )
        .unwrap();
        assert_eq!(read(&path).last_meeting, None);
        assert!(read(&path).last.is_some());
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read(&path), RolloverState::default());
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
    }
}
