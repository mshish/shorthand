use crate::actions::ACTION_MAP;
use crate::follow_stream::FollowMode;
use crate::managers::audio::AudioRecordingManager;
use crate::settings::ShortcutActivation;
use crate::shorthand::capture_command::{self, CaptureState};
use crate::shorthand::mode::{self, Mode};
use log::{debug, error, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

const DEBOUNCE: Duration = Duration::from_millis(30);
const RELEASE_GRACE: Duration = Duration::from_millis(50);

/// Recording phase events for windows that follow along (onboarding's Try it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum RecordingPhase {
    /// Recording began.
    Started,
    /// The key came up before the hold threshold (or the binding toggles):
    /// recording stays on until the next press.
    Locked,
    /// Recording ended; transcription follows.
    Stopped,
    /// The session was cancelled.
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct RecordingStateEvent {
    pub phase: RecordingPhase,
}

fn emit_recording_phase(app: &AppHandle, phase: RecordingPhase) {
    if let Err(e) = (RecordingStateEvent { phase }).emit(app) {
        warn!("Failed to emit recording state {phase:?}: {e}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PttAction {
    Passthrough,
    DeferRelease,
    CancelRelease,
}

/// A key-up deferred by `RELEASE_GRACE` so a synthesized X11 auto-repeat
/// press can cancel it (#1539). When the grace elapses the hold is resolved
/// by [`CoordinatorState::finish_hold`] (recording) or
/// [`CoordinatorState::finish_pending_hold`] (press remembered while busy).
struct PendingRelease {
    binding_id: String,
    hotkey_string: String,
    deadline: Instant,
    /// When the key actually went up. The hold duration is measured to this
    /// instant, not to the grace expiry.
    released_at: Instant,
    /// Holds at least this long stop recording; shorter ones lock it on.
    /// Push-to-talk passes zero so every release stops.
    hold_threshold: Duration,
}

/// A press that arrived while the pipeline was still busy processing the
/// previous transcription. Toggle-style triggers (SIGUSR2, CLI flags, some
/// pedal setups) flip state on every edge, so dropping a busy press desyncs
/// the parity: the next edge starts a recording nobody will ever stop.
struct PendingPress {
    binding_id: String,
    hotkey_string: String,
    /// The real key-down time, so a hold that straddles the drain is still
    /// measured from when the user pressed, not from when recording began.
    pressed_at: Instant,
    /// The recording will start locked on when the pipeline drains: set from
    /// the start for toggle, and for hold-or-toggle once the key came back up
    /// within the threshold (a tap). An unlocked pending press is a key we
    /// believe is still held.
    locked: bool,
}

impl PendingPress {
    fn remembered(&self) -> Remembered {
        if self.locked {
            Remembered::Locked
        } else {
            Remembered::Held
        }
    }
}

/// What kind of press is already waiting for the pipeline to drain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remembered {
    /// The key is still down as far as we know.
    Held,
    /// A toggle press or a classified tap: it will start a locked session.
    Locked,
}

/// Bookkeeping for the key press that started the current recording.
struct Hold {
    pressed_at: Instant,
    /// Recording outlives the key: the next press stops it, releases are
    /// ignored. Always set for toggle; set for hold-or-toggle once a release
    /// has been classified as a tap.
    locked: bool,
}

/// What to do with an input that arrives while the pipeline is busy
/// (`Stage::Processing`). `remembered` is the press for the same binding
/// already waiting for the pipeline to drain, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BusyAction {
    /// Ignore the input entirely.
    Ignore,
    /// Remember the press; start recording when the pipeline finishes.
    Remember,
    /// This press cancels a previously remembered press: two presses during
    /// one busy window net to no-op, exactly as a press stops a locked
    /// session once recording.
    Forget,
}

fn classify_busy_input(
    is_pressed: bool,
    mode: ShortcutActivation,
    remembered: Option<Remembered>,
) -> BusyAction {
    use ShortcutActivation::*;
    match (mode, is_pressed, remembered) {
        // Toggle: presses alternate remember/forget to preserve parity.
        (Toggle, true, Some(_)) => BusyAction::Forget,
        (Toggle, true, None) => BusyAction::Remember,
        // Toggle mode ignores releases.
        (Toggle, false, _) => BusyAction::Ignore,
        // Hold modes: a press while busy means the user is holding the key —
        // start as soon as the pipeline drains. A press on a queued tap stops
        // it (parity); a press while the key is already down is a repeat.
        (PushToTalk | HoldOrToggle, true, None) => BusyAction::Remember,
        (PushToTalk | HoldOrToggle, true, Some(Remembered::Locked)) => BusyAction::Forget,
        (PushToTalk | HoldOrToggle, true, Some(Remembered::Held)) => BusyAction::Ignore,
        // Releases of a held pending press are deferred by the grace window
        // before reaching here and resolved by `finish_pending_hold`; any
        // other release (no press remembered, or already locked) is noise.
        (PushToTalk | HoldOrToggle, false, _) => BusyAction::Ignore,
    }
}

/// Pipeline lifecycle.
///
/// `Recording`/`Processing` carry the whole capture context — not just
/// `binding_id` — so nothing downstream has to re-derive it. Before this,
/// "what is happening right now" was spread across this `Stage`, the
/// follow-stream hub's own active session, `AudioRecordingManager::is_recording`,
/// the `shorthand::mode` cell, and a `LAST_BEGUN_SESSION` atomic; each fix to
/// one of them re-derived state from the others, and each re-derivation
/// became its own race (see actions.rs's `FollowStreamSessionGuard` history
/// and this module's `capture_state_for_decision`). `Stage` is now the single
/// owner of `mode` and `publication_session` for the capture in flight, and
/// every other module receives them explicitly instead of re-reading a
/// separate source that a newer capture could already have overwritten.
///
/// `publication_enabled` is resolved once immediately before the start effect
/// runs, then carried into `Processing` so the subscription snapshot cannot
/// drift from the setting that governed that capture. It is set to `false` if
/// publication is suppressed while that capture is in flight.
///
/// `publication_session` is `Option<u64>` because a mode whose own
/// `follow_stream_enabled` is off records without `hub.begin()` ever being
/// called — `None` means "recording, but nothing was published", not
/// "unknown". It starts `None` in `Recording` (the id isn't known until
/// `hub.begin()` actually runs, inside the `Effect::Start` this produces) and
/// is filled in by `on_start_result` once that call reports what it
/// allocated.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Idle,
    Recording {
        binding_id: String,
        mode: Mode,
        /// The per-mode publication setting resolved once before the start
        /// effect runs. `None` exists only during the pure state machine's
        /// optimistic transition; `run_effect` fills it before exposing the
        /// state to the follow-stream hub or opening the recorder.
        publication_enabled: Option<bool>,
        publication_session: Option<u64>,
    },
    Processing {
        binding_id: String,
        mode: Mode,
        publication_enabled: Option<bool>,
        publication_session: Option<u64>,
    },
}

/// A keyboard/signal edge for a transcribe binding.
struct InputEvent {
    binding_id: String,
    hotkey_string: String,
    is_pressed: bool,
    mode: ShortcutActivation,
    /// Hold-or-toggle: minimum press duration that counts as a hold.
    hold_threshold: Duration,
    /// External triggers (SIGUSR2, CLI flags) rather than physical keys.
    /// They fire on every edge by design and must never be debounced —
    /// dropping one desyncs toggle parity and wedges recording on.
    external: bool,
    /// When the sender observed the edge, not when the coordinator thread
    /// dequeues it. The coordinator executes `Effect::Start` inline, and the
    /// first activation after startup spends hundreds of milliseconds
    /// initializing the microphone; a release queued behind that block must
    /// still be measured from the real key-up, or a short tap classifies as
    /// a hold and the just-started recording stops with zero samples
    /// (#2089). The loop passes this as the `now` of `on_input`.
    received_at: Instant,
}

impl InputEvent {
    /// The hold duration at or above which a release stops recording.
    fn effective_hold_threshold(&self) -> Duration {
        match self.mode {
            ShortcutActivation::HoldOrToggle => self.hold_threshold,
            // Every release stops; toggle never defers releases at all.
            ShortcutActivation::PushToTalk | ShortcutActivation::Toggle => Duration::ZERO,
        }
    }
}

/// A side effect decided by [`CoordinatorState`]; the coordinator thread is
/// the only executor. Keeping decisions pure lets tests drive the exact
/// production transitions without a Tauri `AppHandle` or real timers.
#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Start {
        binding_id: String,
        hotkey_string: String,
        /// Whether the mode being started should publish to the follow-stream
        /// hub. `Some(v)` is already decided by
        /// `decide_explicit_capture`, which resolved `publication_enabled` via `apply_mode` to
        /// feed `capture_command::decide` (see the `Command::ExplicitCapture`
        /// arm below) — that is the *same* read `actions.rs` used to redo on
        /// its own, later, after the entire pre-recording prefix (model
        /// kickoff, tray, overlay, settings/stream plan) and
        /// `try_start_recording`. Two reads of one setting, straddling that
        /// window, meant publication could be switched off in between: the
        /// first read let `decide` answer `Forward`, the capture started for
        /// real, and the second read then made `actions.rs` skip `hub.begin`
        /// silently — no `refused` (nothing was refused), no `start_failed`
        /// (nothing failed), just a live capture no follower ever saw a
        /// `begin` for. Carrying the decision here instead of a second
        /// `Option` closes that window by construction: there is only ever
        /// one read for an explicit start. `None` is the still-pure hotkey/PTT
        /// path; `run_effect`, where settings are reachable, resolves it once
        /// before starting and passes the resulting `Some(v)` both to
        /// `actions.rs` and the capture-state mirror.
        publication_enabled: Option<bool>,
    },
    Stop {
        binding_id: String,
        hotkey_string: String,
        /// Carried straight from `Stage`'s own copy (see its doc comment) so
        /// the executor can pass it into `ShortcutAction::stop` explicitly.
        publication_session: Option<u64>,
    },
}

/// Commands processed sequentially by the coordinator thread.
enum Command {
    Input(InputEvent),
    Cancel {
        recording_was_active: bool,
    },
    ProcessingFinished,
    /// An explicit `--start-assisted-notes` / `--stop-assisted-notes`
    /// command. Handled by [`decide_explicit_capture`] rather than folded
    /// into `Command::Input`/`on_input`: `on_input` carries the "remembered
    /// press" replay machinery (busy-pipeline remember/forget), which exists
    /// so a toggle's parity survives a busy window. An explicit command must
    /// never be replayed like that — a stale one firing after the caller has
    /// moved on would reintroduce the exact toggle-retry bug this command
    /// exists to close (see `shorthand::capture_command`'s module doc) — so
    /// it is decided once, directly, against whatever `Stage` is current
    /// when it is dequeued, and never queued for later.
    ExplicitCapture {
        op: capture_command::ExplicitOp,
        /// The binding to start (e.g. `"assisted_notes"`); also used to
        /// derive the command's `Mode` via `mode::mode_for_binding`. Stopping
        /// instead targets whatever binding `Stage::Recording` actually
        /// names, so the `_with_post_process` distinction is never lost (see
        /// `decide_explicit_capture`).
        binding_id: String,
        /// Whether a start is refused with `PublicationDisabled` when the
        /// mode's follow-stream toggle is off. `true` for the CLI flags,
        /// whose caller is a follower that could not otherwise observe the
        /// start. `false` for the tray menu: a person clicked it and sees
        /// the capture start, so there is nothing to make observable.
        /// Whether the capture then *publishes* is still the toggle's call.
        require_publication: bool,
        // No `mode_enabled` field here: it used to be resolved by the
        // sender before this command was placed on the channel, which meant
        // a settings change landing between enqueue and dequeue was decided
        // against a snapshot already stale by the time this command actually
        // ran. It is read fresh from Settings inside the coordinator loop
        // instead, at the same moment `Stage` itself is read, right before
        // calling `decide_explicit_capture`.
    },
    /// `mode`'s own `follow_stream_enabled` publication toggle was just
    /// written `false` by one of `change_follow_stream_enabled_setting`,
    /// `change_dictation_settings`, or `change_assisted_notes_settings` —
    /// each an `async` Tauri command running on its own thread, racing the
    /// coordinator thread's own `hub.begin()` call (inside `Effect::Start`,
    /// reached via `run_effect` → `start` → `action.start`) for the capture
    /// that toggle governs. This queue is the ordering mechanism the fix
    /// relies on, not merely a convenient way to reach the hub from a
    /// command handler: dispatching the suppression here, instead of
    /// calling `hub.suppress_if_active` directly from the command, makes it
    /// dequeue on the same single thread that also runs every `hub.begin()`,
    /// so the two can never interleave. Either resulting order is then
    /// correct on its own — this command dequeued before the next
    /// `Effect::Start` means that start's own settings read already sees the
    /// toggle off and skips `hub.begin()` entirely; dequeued after means a
    /// session already exists for this command to end. Without going
    /// through this queue, a settings command could find no active session
    /// yet (nothing to suppress) only for a capture already in flight to
    /// call `hub.begin()` immediately after, publishing a session for a mode
    /// whose toggle is now off with nothing left to close it — exactly the
    /// leak `suppress_if_active` exists to prevent.
    ///
    /// The settings write itself still happens synchronously on the calling
    /// command's own thread, before this command is sent — it must land
    /// before the enqueue, or a `hub.begin()` dequeued ahead of this command
    /// could still observe the old value. Each of the three call sites
    /// already writes settings before sending this.
    SuppressPublication {
        mode: FollowMode,
    },
}

/// Decide whether a key-up should be deferred (so auto-repeat can cancel it)
/// or a key-down cancels a deferred release. `hold_to_talk` is whether a
/// release currently ends the session: true for push-to-talk and for an
/// unlocked hold-or-toggle session, false for toggle and a locked session.
/// `held_binding` is the binding whose key we believe is down — the one
/// recording, or the one remembered while the pipeline is busy.
fn classify_ptt_event(
    pending_release_binding: Option<&str>,
    is_pressed: bool,
    hold_to_talk: bool,
    binding_id: &str,
    held_binding: Option<&str>,
) -> PttAction {
    if !hold_to_talk {
        return PttAction::Passthrough;
    }

    if is_pressed {
        if pending_release_binding == Some(binding_id) {
            PttAction::CancelRelease
        } else {
            PttAction::Passthrough
        }
    } else if held_binding == Some(binding_id) && pending_release_binding.is_none() {
        PttAction::DeferRelease
    } else {
        PttAction::Passthrough
    }
}

/// Pure lifecycle state machine: owns every transition decision (release
/// grace, hold-vs-tap classification, debounce, busy-pipeline
/// remember/forget, cancel, drain). Produces [`Effect`]s instead of touching
/// the app, so unit tests exercise the real production logic.
///
/// All three activation modes run through one machine. A recording starts on
/// key-down in every mode; what differs is how it ends:
///
/// * push-to-talk — every release stops (hold threshold of zero)
/// * toggle — releases are ignored, the next press stops (locked from the start)
/// * hold-or-toggle — a release after a long hold stops; a release after a
///   short tap locks the session, and the next press stops
struct CoordinatorState {
    stage: Stage,
    hold: Option<Hold>,
    last_press: Option<Instant>,
    pending_release: Option<PendingRelease>,
    pending_press: Option<PendingPress>,
}

impl CoordinatorState {
    fn new() -> Self {
        Self {
            stage: Stage::Idle,
            hold: None,
            last_press: None,
            pending_release: None,
            pending_press: None,
        }
    }

    /// Deadline of the deferred release, if any — drives `recv_timeout`.
    fn grace_deadline(&self) -> Option<Instant> {
        self.pending_release.as_ref().map(|p| p.deadline)
    }

    /// Whether the current session (recording, or remembered for the drain)
    /// outlives the key, so releases are ignored and the next press ends it.
    fn is_locked(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| h.locked)
            || self.pending_press.as_ref().is_some_and(|p| p.locked)
    }

    /// A recording is running and outlives its key (a tap, or toggle mode).
    fn is_recording_locked(&self) -> bool {
        matches!(self.stage, Stage::Recording { .. })
            && self.hold.as_ref().is_some_and(|h| h.locked)
    }

    fn on_input(&mut self, input: InputEvent, now: Instant) -> Option<Effect> {
        let pending_release_binding = self
            .pending_release
            .as_ref()
            .map(|pending| pending.binding_id.as_str());
        let held_binding = match &self.stage {
            Stage::Recording { binding_id, .. } => Some(binding_id.as_str()),
            Stage::Processing { .. } => self.pending_press.as_ref().map(|p| p.binding_id.as_str()),
            Stage::Idle => None,
        };
        let hold_to_talk = input.mode != ShortcutActivation::Toggle && !self.is_locked();

        match classify_ptt_event(
            pending_release_binding,
            input.is_pressed,
            hold_to_talk,
            &input.binding_id,
            held_binding,
        ) {
            PttAction::CancelRelease => {
                self.pending_release = None;
                return None;
            }
            PttAction::DeferRelease => {
                self.pending_release = Some(PendingRelease {
                    hold_threshold: input.effective_hold_threshold(),
                    binding_id: input.binding_id,
                    hotkey_string: input.hotkey_string,
                    deadline: now + RELEASE_GRACE,
                    released_at: now,
                });
                return None;
            }
            PttAction::Passthrough => {}
        }

        // Debounce rapid-fire press events (key repeat / double-tap).
        // Releases in the hold modes are deferred above to absorb X11 auto-repeat.
        // External triggers are exempt: each one is a deliberate edge from the
        // user's own integration, and dropping it desyncs toggle parity.
        if input.is_pressed && !input.external {
            if self
                .last_press
                .is_some_and(|t| now.duration_since(t) < DEBOUNCE)
            {
                debug!("Debounced press for '{}'", input.binding_id);
                return None;
            }
            self.last_press = Some(now);
        }

        // A busy pipeline can't accept lifecycle changes now: classify the
        // input against any already-remembered press instead of dropping it
        // silently.
        if let Stage::Processing { .. } = self.stage {
            // Only one press can be remembered. Once a binding has claimed it,
            // inputs for a different binding are ignored — the same rule as a
            // different binding pressed while recording — rather than silently
            // replacing the remembered press and breaking its parity.
            if let Some(pending) = &self.pending_press {
                if pending.binding_id != input.binding_id {
                    debug!(
                        "Ignoring input for '{}': '{}' is already pending",
                        input.binding_id, pending.binding_id
                    );
                    return None;
                }
            }
            let remembered = self.pending_press.as_ref().map(|p| p.remembered());
            match classify_busy_input(input.is_pressed, input.mode, remembered) {
                BusyAction::Remember => {
                    debug!(
                        "Remembering press for '{}': pipeline busy",
                        input.binding_id
                    );
                    self.pending_press = Some(PendingPress {
                        // Toggle never ends on a release: locked from the start.
                        locked: input.mode == ShortcutActivation::Toggle,
                        binding_id: input.binding_id,
                        hotkey_string: input.hotkey_string,
                        pressed_at: now,
                    });
                }
                BusyAction::Forget => {
                    debug!("Forgetting remembered press for '{}'", input.binding_id);
                    self.pending_press = None;
                }
                BusyAction::Ignore => {
                    debug!("Ignoring input for '{}': pipeline busy", input.binding_id);
                }
            }
            return None;
        }

        if input.is_pressed {
            match &self.stage {
                Stage::Idle => {
                    // Toggle never ends on a release: locked from the start.
                    let locked = input.mode == ShortcutActivation::Toggle;
                    // Hotkey path: nobody asked for a stream, so there is no
                    // pre-decided publication value to carry -- `None` lets
                    // `run_effect` resolve it, same as always.
                    return Some(self.begin_recording(
                        input.binding_id,
                        input.hotkey_string,
                        now,
                        locked,
                        None,
                    ));
                }
                Stage::Recording { binding_id, .. } if binding_id == &input.binding_id => {
                    // A locked session ends on the next press. In toggle mode
                    // every press ends it, even if the recording began under a
                    // hold mode (the setting changed mid-recording) — otherwise
                    // nothing but Escape could stop it.
                    if self.is_locked() || input.mode == ShortcutActivation::Toggle {
                        return Some(self.begin_processing(input.binding_id, input.hotkey_string));
                    }
                    // The key is still held (its release will end this
                    // recording), so a repeated press means nothing.
                    debug!("Ignoring press for '{}': key is held", input.binding_id);
                }
                _ => debug!(
                    "Ignoring press for '{}': another binding is recording",
                    input.binding_id
                ),
            }
        } else if hold_to_talk
            && matches!(&self.stage, Stage::Recording { binding_id, .. } if binding_id == &input.binding_id)
        {
            // A release that was not deferred (one is already pending for this
            // binding): resolve it immediately rather than dropping it.
            let threshold = input.effective_hold_threshold();
            return self.finish_hold(input.binding_id, input.hotkey_string, now, threshold);
        }
        None
    }

    /// The `RELEASE_GRACE` window elapsed with no cancelling press arriving:
    /// resolve the deferred release against whatever that binding's key was
    /// holding — the live recording, or a press remembered while busy.
    fn on_grace_expired(&mut self) -> Option<Effect> {
        let pending = self.pending_release.take()?;
        match &self.stage {
            Stage::Recording { binding_id, .. } if *binding_id == pending.binding_id => self
                .finish_hold(
                    pending.binding_id,
                    pending.hotkey_string,
                    pending.released_at,
                    pending.hold_threshold,
                ),
            Stage::Processing { .. } => {
                self.finish_pending_hold(&pending);
                None
            }
            _ => None,
        }
    }

    /// A press remembered while the pipeline was busy has been released for
    /// real, still before the drain. A completed hold has nothing left to
    /// start; a tap queues a locked session so the drain starts it — the
    /// same hold-vs-tap rule as [`CoordinatorState::finish_hold`].
    fn finish_pending_hold(&mut self, release: &PendingRelease) {
        let Some(pending) = self
            .pending_press
            .as_mut()
            .filter(|p| p.binding_id == release.binding_id)
        else {
            return;
        };
        let held = release
            .released_at
            .saturating_duration_since(pending.pressed_at);
        if held < release.hold_threshold {
            debug!(
                "Tap ({held:?}) for '{}' while busy: will start locked on when the pipeline drains",
                release.binding_id
            );
            pending.locked = true;
        } else {
            debug!(
                "Forgetting remembered press for '{}': released after a {held:?} hold while busy",
                release.binding_id
            );
            self.pending_press = None;
        }
    }

    /// The key that started the current recording has been released for real.
    /// A hold at least `threshold` long stops recording; anything shorter was a
    /// tap, which locks the session on until the next press.
    fn finish_hold(
        &mut self,
        binding_id: String,
        hotkey_string: String,
        released_at: Instant,
        threshold: Duration,
    ) -> Option<Effect> {
        let held = self
            .hold
            .as_ref()
            .map(|h| released_at.saturating_duration_since(h.pressed_at))
            // No hold bookkeeping means we cannot tell a tap from a hold;
            // stopping is the safe reading (it is what push-to-talk always did).
            .unwrap_or(Duration::MAX);
        if held >= threshold {
            return Some(self.begin_processing(binding_id, hotkey_string));
        }
        if let Some(hold) = &mut self.hold {
            debug!("Tap ({held:?}) for '{binding_id}': recording locked on until the next press");
            hold.locked = true;
        }
        None
    }

    fn on_cancel(&mut self, recording_was_active: bool) {
        self.pending_release = None;
        // An explicit cancel abandons any remembered start too — the user
        // asked for silence, not a deferred recording.
        self.pending_press = None;
        // Don't reset during processing — wait for the pipeline to finish.
        if !matches!(self.stage, Stage::Processing { .. })
            && (recording_was_active || matches!(self.stage, Stage::Recording { .. }))
        {
            self.stage = Stage::Idle;
            self.hold = None;
        }
    }

    /// Clears whichever of `pending_press`/`pending_release` would otherwise
    /// contradict what `decide_explicit_capture` just reported for `mode`.
    /// Only called there for `Forward`/`NoOp` outcomes -- a `Refuse` changes
    /// nothing and promises the caller nothing about the capture, so there
    /// is nothing for a later deferred input to contradict (see
    /// `decide_explicit_capture`'s own comment on that exemption).
    ///
    /// Compares by `Mode`, not `binding_id`: `assisted_notes` and
    /// `assisted_notes_with_post_process` are different binding ids for the
    /// same `Mode::AssistedNotes` (see `mode::mode_for_binding`), and a
    /// deferred input remembered under either one is just as able to
    /// contradict a command that names the other.
    fn clear_contradicting_deferred_input(&mut self, op: capture_command::ExplicitOp, mode: Mode) {
        // Only Stop clears `pending_press`: an explicit Stop that reports
        // "stopped" (or "already stopped") must not be followed by a start
        // of the very mode it just stopped once the pipeline drains and
        // this remembered press is taken by `on_processing_finished`. An
        // explicit Start leaves `pending_press` alone entirely -- unlike
        // `pending_release` below, it plays no part in what a Start reports.
        if op == capture_command::ExplicitOp::Stop
            && self
                .pending_press
                .as_ref()
                .is_some_and(|pending| mode::mode_for_binding(&pending.binding_id) == mode)
        {
            self.pending_press = None;
        }
        // Both ops clear `pending_release`: after an explicit Stop it is
        // now redundant (the capture is being stopped right here) or stale
        // (nothing of this mode was running to defer a release for); after
        // an explicit Start it would otherwise fire later and stop the very
        // capture the caller was just told is running.
        if self
            .pending_release
            .as_ref()
            .is_some_and(|pending| mode::mode_for_binding(&pending.binding_id) == mode)
        {
            self.pending_release = None;
        }
    }

    fn on_processing_finished(&mut self) -> Option<Effect> {
        self.stage = Stage::Idle;
        self.hold = None;
        let pending = self.pending_press.take()?;
        debug!(
            "Pipeline drained; starting remembered press for '{}'",
            pending.binding_id
        );
        // A remembered hotkey press, replayed once the pipeline drains --
        // still no pre-decided publication value. See `Effect::Start`.
        Some(self.begin_recording(
            pending.binding_id,
            pending.hotkey_string,
            pending.pressed_at,
            pending.locked,
            None,
        ))
    }

    /// Reconcile the optimistic `Stage::Recording` after the executor reports
    /// whether recording actually began (microphone access can be denied, or
    /// a concurrent cancel can race this same start), and, when it did, fold
    /// in the `publication_session` `hub.begin()` allocated — `Stage` didn't
    /// know it yet when `begin_recording` made the optimistic transition,
    /// since `hub.begin()` runs inside the `Effect` this call reports on,
    /// not before it.
    ///
    /// Returns the session id the caller must terminate, if any.
    /// `action.start()` starts the recorder before calling `hub.begin()`
    /// (see actions.rs), so a cancel racing in between can stop the recorder
    /// and find no active hub session to end, and `hub.begin()` then
    /// publishes one anyway for a capture that is already dead. When that
    /// happens `started` is `false` but `publication_session` is `Some`, and
    /// without this return value that session would never learn it is over
    /// — left open until some unrelated later `begin()` happens to notice it
    /// as orphaned (see `FollowStreamHub::begin`), which can be an
    /// arbitrarily long wait and leaves a follower stuck on a `begin` with
    /// no terminal in the meantime. This method itself has no `AppHandle`
    /// and cannot call the hub directly, so it only reports which id, if
    /// any, the impure caller (`run_effect`) must end.
    fn on_start_result(
        &mut self,
        binding_id: &str,
        started: bool,
        publication_session: Option<u64>,
    ) -> Option<u64> {
        let Stage::Recording {
            binding_id: recording_id,
            publication_session: session,
            ..
        } = &mut self.stage
        else {
            return None;
        };
        if recording_id != binding_id {
            return None;
        }
        if started {
            *session = publication_session;
            None
        } else {
            self.stage = Stage::Idle;
            self.hold = None;
            publication_session
        }
    }

    fn set_recording_publication_enabled(&mut self, binding_id: &str, enabled: bool) {
        if let Stage::Recording {
            binding_id: recording_id,
            publication_enabled,
            ..
        } = &mut self.stage
        {
            if recording_id == binding_id {
                *publication_enabled = Some(enabled);
            }
        }
    }

    /// Records that a settings change ended publication for the in-flight
    /// capture. The hub closes the active wire session separately; keeping
    /// the resolved bit on `Stage` in sync prevents a later Recording →
    /// Processing transition from restoring `publishing:true` after the user
    /// already switched it off.
    fn mark_publication_suppressed(&mut self, suppressed_mode: FollowMode) {
        let active = match &mut self.stage {
            Stage::Recording {
                mode,
                publication_enabled,
                ..
            }
            | Stage::Processing {
                mode,
                publication_enabled,
                ..
            } => Some((*mode, publication_enabled)),
            Stage::Idle => None,
        };
        if let Some((mode, publication_enabled)) = active {
            if FollowMode::from(mode) == suppressed_mode {
                *publication_enabled = Some(false);
            }
        }
    }

    /// Optimistic transition to `Recording`; rolled back via
    /// [`CoordinatorState::on_start_result`] if the effect fails to start
    /// recording for real.
    ///
    /// `pressed_at`/`locked` seed the hold bookkeeping (see [`Hold`]).
    /// `publication_enabled` becomes `Effect::Start`'s field of the same
    /// name -- see its doc comment for why this is threaded through rather
    /// than resolved here or in `actions.rs` alone. Every caller except
    /// `decide_explicit_capture` passes `None`.
    fn begin_recording(
        &mut self,
        binding_id: String,
        hotkey_string: String,
        pressed_at: Instant,
        locked: bool,
        publication_enabled: Option<bool>,
    ) -> Effect {
        let mode = mode::mode_for_binding(&binding_id);
        self.stage = Stage::Recording {
            binding_id: binding_id.clone(),
            mode,
            publication_enabled,
            // Not known yet -- see `on_start_result`.
            publication_session: None,
        };
        self.hold = Some(Hold { pressed_at, locked });
        Effect::Start {
            binding_id,
            hotkey_string,
            publication_enabled,
        }
    }

    fn begin_processing(&mut self, binding_id: String, hotkey_string: String) -> Effect {
        // Every caller only reaches here while `self.stage` is `Recording`
        // for this exact binding (see each call site's own guard above), so
        // its `mode`/`publication_enabled`/`publication_session` are simply
        // carried forward rather than re-derived. The fallback branch is
        // defensive only: it should be unreachable given those guards.
        let (mode, publication_enabled, publication_session) = match &self.stage {
            Stage::Recording {
                mode,
                publication_enabled,
                publication_session,
                ..
            } => (*mode, *publication_enabled, *publication_session),
            _ => (mode::mode_for_binding(&binding_id), None, None),
        };
        self.stage = Stage::Processing {
            binding_id: binding_id.clone(),
            mode,
            publication_enabled,
            publication_session,
        };
        self.hold = None;
        Effect::Stop {
            binding_id,
            hotkey_string,
            publication_session,
        }
    }
}

/// Classifies `stage` into the `CaptureState` [`capture_command::decide`]
/// needs. `Stage` supplies both phase and mode. `processing_mode` is retained
/// only as a debug assertion against the older active-mode cell so a future
/// lifecycle change cannot let that legacy downstream resolver drift silently;
/// it is never the value reported to either command policy or followers.
///
/// `Stage::Processing` maps to its own `CaptureState::Processing(mode)`
/// — never to `Idle`, and never folded into `Recording` the way an earlier
/// version of this classifier did. Not `Idle`: even though the recording it
/// followed has already stopped by the time any command reaches this
/// classifier (`AudioRecordingManager::stop_recording` runs to completion
/// synchronously inside `Effect::Stop`, handled on this same single thread
/// before the next command is ever read, so the mic is provably closed
/// already), `Stage::Processing` itself hasn't cleared — `on_processing_finished`
/// resets `stage` to `Idle` unconditionally once the pipeline drains, and
/// mapping this window to `Idle` here would let an explicit `Start` forward
/// immediately and land a second `Stage::Recording` on top of it, which that
/// unconditional reset would then silently stomp back to `Idle` out from
/// under a capture that is genuinely running. Not folded into `Recording`:
/// `decide` treats `Recording(mode)` as `NoOp` for a same-mode `Start`, which
/// is correct there because that capture really is still running — but the
/// mic behind `Processing` is already closed, so a `NoOp` there would report
/// success while starting nothing, exactly the silent-command bug this
/// command exists to close. Its own `Processing` variant lets `decide` refuse
/// every `Start` observed here as `Busy`, same mode or not, so the decision
/// is always an observable record rather than a no-op that can never be told
/// apart from "nothing needed to happen".
fn capture_state_for_decision(stage: &Stage, processing_mode: Mode) -> CaptureState {
    match stage {
        Stage::Idle => CaptureState::Idle,
        // `Stage` now carries its own `mode`, computed once by
        // `begin_recording`/`begin_processing` from the same
        // `mode::mode_for_binding` this used to call again here — reading it
        // back is the same value, not a behaviour change.
        Stage::Recording { mode, .. } => CaptureState::Recording(*mode),
        Stage::Processing { mode, .. } => {
            debug_assert_eq!(*mode, processing_mode);
            CaptureState::Processing(*mode)
        }
    }
}

/// What handling an explicit capture command resolved to: an [`Effect`] to
/// execute, or an outcome with no effect at all.
#[derive(Debug, PartialEq, Eq)]
enum ExplicitOutcome {
    Effect(Effect),
    NoOp,
    Refuse(capture_command::RefusalReason),
}

/// Decides — and, for `Forward`, performs — the `CoordinatorState` transition
/// for an explicit start/stop command. Mutates `state.stage` only when it
/// returns `ExplicitOutcome::Effect`, exactly like `CoordinatorState::on_input`
/// does for a toggle press, but by calling `begin_recording`/`begin_processing`
/// directly instead of going through `on_input`'s PTT/debounce/busy-remember
/// branches — see the `Command::ExplicitCapture` doc for why those must be
/// bypassed here.
///
/// Reuses the pure `capture_command::decide` for the actual policy, fed by
/// `capture_state_for_decision` above instead of an external snapshot. Since
/// both the classification and the execution happen inside the single
/// command dequeued from the coordinator's channel, a second explicit command
/// sent immediately after the first is guaranteed to observe the first one's
/// already-applied `Stage` transition — closing the decide-then-toggle race
/// where two retries could each observe `Idle` and one would start what the
/// other then stopped.
#[cfg(test)]
fn decide_explicit_capture(
    state: &mut CoordinatorState,
    op: capture_command::ExplicitOp,
    binding_id: &str,
    mode_enabled: bool,
    publication_enabled: bool,
    processing_mode: Mode,
) -> ExplicitOutcome {
    decide_explicit_capture_gated(
        state,
        op,
        binding_id,
        mode_enabled,
        publication_enabled,
        true,
        processing_mode,
    )
}

/// [`decide_explicit_capture`] with the publication gate made optional — see
/// `Command::ExplicitCapture::require_publication`. Only the *refusal* is
/// skipped: the real `publication_enabled` is still what `Effect::Start`
/// carries, so a tray start of a mode whose toggle is off never publishes.
fn decide_explicit_capture_gated(
    state: &mut CoordinatorState,
    op: capture_command::ExplicitOp,
    binding_id: &str,
    mode_enabled: bool,
    publication_enabled: bool,
    require_publication: bool,
    processing_mode: Mode,
) -> ExplicitOutcome {
    let mode = mode::mode_for_binding(binding_id);
    let capture = capture_state_for_decision(&state.stage, processing_mode);
    let decision = capture_command::decide(
        op,
        mode,
        mode_enabled,
        publication_enabled || !require_publication,
        capture,
    );
    // A Refuse leaves the capture exactly as it was and promises the caller
    // nothing about it, so there is nothing here yet for a deferred input to
    // contradict; only Forward and NoOp report an outcome ("it started",
    // "it's already running/stopped") that a subsequently-firing deferred
    // press or release could otherwise falsify. See
    // `CoordinatorState::clear_contradicting_deferred_input`.
    if !matches!(decision, capture_command::Decision::Refuse(_)) {
        state.clear_contradicting_deferred_input(op, mode);
    }
    match decision {
        capture_command::Decision::Forward => match op {
            // The same `publication_enabled` just fed to `capture_command::decide`
            // above, carried onto `Effect::Start` verbatim instead of left for
            // `actions.rs` to re-read later -- see `Effect::Start`'s doc
            // comment for the unobservable-start bug a second, later read
            // used to allow. Locked from the start: no key is held, so no
            // release may end it, and it ends on an explicit stop or the next
            // press of its binding, exactly like a toggle.
            capture_command::ExplicitOp::Start => ExplicitOutcome::Effect(state.begin_recording(
                binding_id.to_string(),
                "CLI".to_string(),
                Instant::now(),
                true,
                Some(publication_enabled),
            )),
            // Stop must end whatever binding is actually recording, not the
            // canonical one passed in: the `_with_post_process` variant
            // differs in whether the finished transcript gets post-processed,
            // and using the wrong binding here would silently drop that step.
            capture_command::ExplicitOp::Stop => match &state.stage {
                Stage::Recording {
                    binding_id: active_id,
                    mode: active_mode,
                    ..
                } if *active_mode == mode => {
                    let active_id = active_id.clone();
                    ExplicitOutcome::Effect(state.begin_processing(active_id, "CLI".to_string()))
                }
                // `decide` said Forward off the conservative Processing
                // mapping above, but there is no live binding left for a
                // second stop to act on — the first one already ran. Nothing
                // to do; the in-flight pipeline finishes on its own.
                _ => ExplicitOutcome::NoOp,
            },
        },
        capture_command::Decision::NoOp => {
            // "Already running" must stay true once reported: a capture this
            // mode began from a held key would otherwise still end on that
            // key's release. Lock it, exactly as a Forward start is locked.
            if op == capture_command::ExplicitOp::Start
                && matches!(&state.stage, Stage::Recording { mode: active, .. } if *active == mode)
            {
                if let Some(hold) = &mut state.hold {
                    hold.locked = true;
                }
            }
            ExplicitOutcome::NoOp
        }
        capture_command::Decision::Refuse(reason) => ExplicitOutcome::Refuse(reason),
    }
}

/// Serialises all transcription lifecycle events through a single thread
/// to eliminate race conditions between keyboard shortcuts, signals, and
/// the async transcribe-paste pipeline. The thread is a thin shell: it
/// transports commands to the pure [`CoordinatorState`] and executes the
/// returned [`Effect`]s.
pub struct TranscriptionCoordinator {
    tx: Sender<Command>,
}

pub fn is_transcribe_binding(id: &str) -> bool {
    matches!(
        id,
        "transcribe"
            | "transcribe_with_post_process"
            | "dictate"
            | "dictate_with_post_process"
            | "assisted_notes"
            | "assisted_notes_with_post_process"
    )
}

impl TranscriptionCoordinator {
    pub fn new(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::channel();

        thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut state = CoordinatorState::new();

                loop {
                    let cmd = if let Some(deadline) = state.grace_deadline() {
                        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                            Ok(cmd) => cmd,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                let was_locked = state.is_recording_locked();
                                if let Some(effect) = state.on_grace_expired() {
                                    run_effect(&app, &mut state, effect);
                                }
                                if !was_locked && state.is_recording_locked() {
                                    emit_recording_phase(&app, RecordingPhase::Locked);
                                }
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match rx.recv() {
                            Ok(cmd) => cmd,
                            Err(_) => break,
                        }
                    };

                    let was_locked = state.is_recording_locked();
                    match cmd {
                        Command::Input(input) => {
                            if let Some(effect) = dispatch_input(&mut state, input) {
                                run_effect(&app, &mut state, effect);
                            }
                        }
                        Command::Cancel {
                            recording_was_active,
                        } => {
                            // A cancel while transcribing ends the take too.
                            let busy = recording_was_active
                                || matches!(state.stage, Stage::Processing { .. });
                            state.on_cancel(recording_was_active);
                            if busy {
                                emit_recording_phase(&app, RecordingPhase::Cancelled);
                            }
                            publish_capture_state(&app, &state);
                        }
                        Command::ProcessingFinished => {
                            if let Some(effect) = state.on_processing_finished() {
                                run_effect(&app, &mut state, effect);
                            } else {
                                publish_capture_state(&app, &state);
                            }
                        }
                        Command::ExplicitCapture {
                            op,
                            binding_id,
                            require_publication,
                        } => {
                            // Resolved here, at dequeue time, rather than by
                            // the sender before this command was placed on
                            // the channel — see `Command::ExplicitCapture`'s
                            // doc comment for the stale-snapshot window that
                            // would otherwise open between enqueue and
                            // dequeue. Both `mode_enabled` and
                            // `publication_enabled` come from the same
                            // `get_settings` read so they can never
                            // disagree about which settings snapshot they
                            // describe.
                            let settings = crate::settings::get_settings(&app);
                            // The mode this command would start, derived the
                            // same way `Stage` itself will label it — not
                            // `mode::active`, which names the *previously*
                            // started capture and would be stale for a start
                            // that has not happened yet. `apply_mode` must be
                            // gated on the exact same value `actions.rs` gates
                            // `hub.begin` on (its `follow_stream_enabled`,
                            // via `resolve_settings`), or the two could decide
                            // differently and this command could be forwarded
                            // only for `actions.rs` to silently start a
                            // capture with no `begin` ever reaching a
                            // follower.
                            let requested_mode = mode::mode_for_binding(&binding_id);
                            let mode_enabled = mode::enabled(&settings, requested_mode);
                            let publication_enabled = crate::shorthand::dictation::apply_mode(
                                settings.clone(),
                                requested_mode,
                            )
                            .follow_stream_enabled;
                            let outcome = decide_explicit_capture_gated(
                                &mut state,
                                op,
                                &binding_id,
                                mode_enabled,
                                publication_enabled,
                                require_publication,
                                mode::active(&app),
                            );
                            run_explicit_outcome(&app, &mut state, op, &binding_id, outcome);
                        }
                        Command::SuppressPublication { mode } => {
                            // The queue ordering against `hub.begin()` remains
                            // the privacy guarantee (see this command's doc
                            // comment). `Stage` also retains the resolved
                            // publication bit now, solely for `capture_state`,
                            // so mark it false before the hub atomically ends
                            // the publication. Without this small state update,
                            // a later stop would carry the start-time `true`
                            // into Processing and falsely restore
                            // `publishing:true` for late subscribers.
                            state.mark_publication_suppressed(mode);
                            if let Some(hub) = crate::follow_stream::hub(&app) {
                                hub.suppress_if_active(mode);
                            }
                        }
                    }
                    if !was_locked && state.is_recording_locked() {
                        emit_recording_phase(&app, RecordingPhase::Locked);
                    }
                }
                debug!("Transcription coordinator exited");
            }));
            if let Err(e) = result {
                error!("Transcription coordinator panicked: {e:?}");
            }
            // Whether the loop above exited normally or panicked out, this
            // thread is the capture lifecycle's only owner, so nothing can
            // manage an in-flight publication any more: no stop can be
            // decided for it, and no `SuppressPublication` still sitting in
            // the queue will ever be dequeued. A session left open here
            // would keep publishing a transcript with nothing able to end
            // it.
            //
            // This is also what closes the last gap in `suppress_publication`
            // below: that function falls back to a direct hub call when its
            // `send` fails, but a successful `send` only proves the receiver
            // existed at enqueue time -- a panic between the enqueue and the
            // dequeue drops the queued suppression after the settings
            // command has already returned. Ending the session from the exit
            // path covers that without making every publication toggle wait
            // on a synchronous acknowledgement from this thread.
            if let Some(hub) = crate::follow_stream::hub(&app) {
                hub.cancel_active();
            }
        });

        Self { tx }
    }

    /// Send a keyboard input event for a transcribe binding. `hold_threshold`
    /// only matters for [`ShortcutActivation::HoldOrToggle`].
    pub fn send_input(
        &self,
        binding_id: &str,
        hotkey_string: &str,
        is_pressed: bool,
        mode: ShortcutActivation,
        hold_threshold: Duration,
    ) {
        self.send(
            binding_id,
            hotkey_string,
            is_pressed,
            mode,
            hold_threshold,
            false,
        );
    }

    /// Send an external trigger (SIGUSR2, CLI flag). Always a toggle press,
    /// always exempt from debounce — see [`InputEvent::external`].
    pub fn send_external_input(&self, binding_id: &str, source: &str) {
        self.send(
            binding_id,
            source,
            true,
            ShortcutActivation::Toggle,
            Duration::ZERO,
            true,
        );
    }

    fn send(
        &self,
        binding_id: &str,
        hotkey_string: &str,
        is_pressed: bool,
        mode: ShortcutActivation,
        hold_threshold: Duration,
        external: bool,
    ) {
        if self
            .tx
            .send(Command::Input(InputEvent {
                binding_id: binding_id.to_string(),
                hotkey_string: hotkey_string.to_string(),
                is_pressed,
                mode,
                hold_threshold,
                external,
                received_at: Instant::now(),
            }))
            .is_err()
        {
            warn!("Transcription coordinator channel closed");
        }
    }

    pub fn notify_cancel(&self, recording_was_active: bool) {
        if self
            .tx
            .send(Command::Cancel {
                recording_was_active,
            })
            .is_err()
        {
            warn!("Transcription coordinator channel closed");
        }
    }

    pub fn notify_processing_finished(&self) {
        if self.tx.send(Command::ProcessingFinished).is_err() {
            warn!("Transcription coordinator channel closed");
        }
    }

    /// Suppresses `mode`'s active publication, if any, from the coordinator
    /// thread rather than the caller's own — see `Command::SuppressPublication`
    /// for why that ordering, not this call itself, is what closes the race
    /// with `hub.begin()`.
    ///
    /// Returns whether the command was actually enqueued. Unlike the sibling
    /// `notify_*` methods above, which just log and drop on a closed channel
    /// because a dropped cancel/processing-finished notification only costs
    /// one missed transition, a dropped suppression here means a follower
    /// keeps receiving a mode's transcript after the user asked to stop
    /// sharing it — silently and permanently. `suppress_publication` below
    /// needs to know when that happened so it can fall back to suppressing
    /// directly instead.
    pub fn notify_publication_suppressed(&self, mode: FollowMode) -> bool {
        let sent = self.tx.send(Command::SuppressPublication { mode }).is_ok();
        if !sent {
            warn!("Transcription coordinator channel closed");
        }
        sent
    }

    /// Send an explicit `--start-assisted-notes` / `--stop-assisted-notes`
    /// command. `binding_id` is the canonical binding to start (e.g.
    /// `"assisted_notes"`); a stop instead targets whatever binding is
    /// actually recording, decided inside the coordinator loop where
    /// `Stage` is authoritative — see [`Command::ExplicitCapture`]. Whether
    /// the mode is enabled is likewise resolved inside that loop, not here,
    /// so it can't go stale between this call and the command being
    /// dequeued.
    pub fn send_explicit_capture(&self, op: capture_command::ExplicitOp, binding_id: &str) {
        self.send_explicit(op, binding_id, true);
    }

    /// The tray menu's Start/Stop items: [`Self::send_explicit_capture`]
    /// without the `PublicationDisabled` refusal — see
    /// `Command::ExplicitCapture::require_publication`.
    pub fn send_tray_capture(&self, op: capture_command::ExplicitOp, binding_id: &str) {
        self.send_explicit(op, binding_id, false);
    }

    fn send_explicit(
        &self,
        op: capture_command::ExplicitOp,
        binding_id: &str,
        require_publication: bool,
    ) {
        if self
            .tx
            .send(Command::ExplicitCapture {
                op,
                binding_id: binding_id.to_string(),
                require_publication,
            })
            .is_err()
        {
            warn!("Transcription coordinator channel closed");
        }
    }
}

/// Entry point for the three settings commands (`change_follow_stream_enabled_setting`,
/// `change_dictation_settings`, `change_assisted_notes_settings`) that must
/// suppress `mode`'s active publication after writing its toggle off. Routes
/// through `TranscriptionCoordinator::notify_publication_suppressed` so the
/// suppression is ordered against `hub.begin()` on the coordinator thread —
/// see `Command::SuppressPublication`'s doc comment for why that ordering is
/// what closes the race.
///
/// Falls back to calling `hub.suppress_if_active` directly in two cases,
/// neither of which is this function reading stale state itself -- both are
/// the coordinator's own send failing to reach a live loop:
///
/// - `try_state::<TranscriptionCoordinator>()` returns `None`. Every other
///   such caller in this codebase (`handle_explicit_assisted_notes_command`
///   in `lib.rs`, `shortcut::handler`, `signal_handle`) just logs and drops
///   the command on `None`, which is fine there: a dropped explicit
///   start/stop simply fails outwardly, visibly, once. In practice this
///   branch should be unreachable: `TranscriptionCoordinator::new` is
///   `app.manage()`d during setup, before any Tauri command reachable from
///   the frontend can run (see `lib.rs`), so every caller of this function
///   already has the same guarantee `handle_explicit_assisted_notes_command`
///   relies on.
/// - `try_state` *does* find a coordinator, but
///   `notify_publication_suppressed` reports the send failed. This is the
///   case the first bullet's guarantee doesn't cover: `TranscriptionCoordinator::new`
///   wraps its loop in `std::panic::catch_unwind` (see there) and exits the
///   thread on a panic, but the managed `Sender` it handed out stays
///   registered in Tauri state regardless -- `try_state` keeps succeeding
///   forever after that. Before `notify_publication_suppressed` reported
///   its send result, this case looked identical to a *successful* enqueue:
///   the settings command returned success, `notify_publication_suppressed`
///   merely logged and dropped the command, and the live hub session kept
///   publishing a transcript the user had just asked to stop sharing --
///   silently, and permanently, since nothing was ever going to dequeue it.
///
/// Either way, dropping a suppression instead leaves a follower silently
/// receiving a mode's transcript after the user told the app to stop
/// sharing it -- a delayed, unordered `suppress_if_active` call (racing
/// `hub.begin()` again, exactly as before this fix) is still strictly
/// better than that permanent leak.
pub fn suppress_publication(app: &AppHandle, mode: FollowMode) {
    let unordered_fallback_reason = match app.try_state::<TranscriptionCoordinator>() {
        Some(coordinator) if coordinator.notify_publication_suppressed(mode) => return,
        Some(_) => {
            "TranscriptionCoordinator channel closed (its thread panicked and exited, \
             see TranscriptionCoordinator::new's catch_unwind)"
        }
        None => "TranscriptionCoordinator not initialized",
    };
    warn!(
        "{unordered_fallback_reason}; suppressing {mode:?} publication directly, without the \
         coordinator queue's ordering guarantee against hub.begin()"
    );
    if let Some(hub) = crate::follow_stream::hub(app) {
        hub.suppress_if_active(mode);
    }
}

fn dispatch_input(state: &mut CoordinatorState, input: InputEvent) -> Option<Effect> {
    let now = input.received_at;
    state.on_input(input, now)
}

fn run_effect(app: &AppHandle, state: &mut CoordinatorState, effect: Effect) {
    match effect {
        Effect::Start {
            binding_id,
            hotkey_string,
            publication_enabled,
        } => {
            // The pure state machine cannot read settings, so hotkey/PTT
            // starts arrive as `None`. Resolve the selected mode once here,
            // before either the recorder or hub sees the transition, then
            // carry that same value through both paths. A second settings
            // read in `actions.rs` would let the capture-state record promise
            // publication while `hub.begin` silently chose the opposite.
            let publication_enabled = publication_enabled.unwrap_or_else(|| {
                let mode = mode::mode_for_binding(&binding_id);
                crate::shorthand::dictation::apply_mode(crate::settings::get_settings(app), mode)
                    .follow_stream_enabled
            });
            state.set_recording_publication_enabled(&binding_id, publication_enabled);
            publish_capture_state(app, state);
            let (started, publication_session) =
                start(app, &binding_id, &hotkey_string, Some(publication_enabled));
            if let Some(orphaned_session) =
                state.on_start_result(&binding_id, started, publication_session)
            {
                // A cancel raced this start between the recorder stopping
                // and `hub.begin()` allocating a session for it (see
                // `on_start_result`'s doc comment); terminate that exact
                // session by id rather than "whatever the hub considers
                // active now" so a follower is never left with a `begin`
                // that never receives a terminal. `hub.cancel` is itself
                // scoped to this id (see `FollowStreamHub::finish_with`), so
                // this is a harmless no-op if some other path already closed
                // or superseded it.
                if let Some(hub) = crate::follow_stream::hub(app) {
                    hub.cancel(orphaned_session);
                }
            }
            if started {
                emit_recording_phase(app, RecordingPhase::Started);
            } else {
                crate::shorthand::continue_notes::withdraw_continue_request();
            }
            publish_capture_state(app, state);
        }
        Effect::Stop {
            binding_id,
            hotkey_string,
            publication_session,
        } => {
            publish_capture_state(app, state);
            stop(app, &binding_id, &hotkey_string, publication_session);
            emit_recording_phase(app, RecordingPhase::Stopped);
        }
    }
}

/// Mirrors the coordinator's authoritative classifier into the settings-free
/// follow-stream hub. This is deliberately the same
/// `capture_state_for_decision` used by explicit start/stop policy, not a
/// second `Stage` match that could drift and tell followers a different phase.
fn publish_capture_state(app: &AppHandle, state: &CoordinatorState) {
    let capture = capture_state_for_decision(&state.stage, mode::active(app));
    let publication_enabled = match &state.stage {
        Stage::Idle => false,
        Stage::Recording {
            publication_enabled,
            ..
        }
        | Stage::Processing {
            publication_enabled,
            ..
        } => publication_enabled.unwrap_or(false),
    };
    if let Some(hub) = crate::follow_stream::hub(app) {
        hub.set_capture_state(capture, publication_enabled);
    }
}

/// Executes what [`decide_explicit_capture`] decided: runs its effect (if
/// any), or reports the no-op/refusal it settled on. Split from that
/// function so the decision itself stays pure and unit-testable without an
/// `AppHandle`, matching `on_input`/`run_effect`'s own split.
fn run_explicit_outcome(
    app: &AppHandle,
    state: &mut CoordinatorState,
    op: capture_command::ExplicitOp,
    binding_id: &str,
    outcome: ExplicitOutcome,
) {
    match outcome {
        ExplicitOutcome::Effect(effect) => run_effect(app, state, effect),
        ExplicitOutcome::NoOp => {
            debug!("{op:?} '{binding_id}': already in the requested state");
            crate::shorthand::continue_notes::withdraw_continue_request();
        }
        ExplicitOutcome::Refuse(reason) => {
            warn!("{op:?} '{binding_id}' refused: {reason:?}");
            crate::shorthand::continue_notes::withdraw_continue_request();
            let mode = mode::mode_for_binding(binding_id);
            if let Some(hub) = crate::follow_stream::hub(app) {
                hub.refused(mode.into(), reason.into());
            }
            // Same courtesy `--toggle-assisted-notes` already gives: raise the
            // app so the user can see the setting that refused it.
            // `PublicationDisabled` joins `ModeDisabled` here for the same
            // reason: both are fixed by flipping a switch in Settings. `Busy`
            // gets none — the fix is not in Settings, and raising the window
            // would interrupt whatever capture is already running.
            if matches!(
                reason,
                capture_command::RefusalReason::ModeDisabled
                    | capture_command::RefusalReason::PublicationDisabled
            ) {
                crate::show_main_window(app);
            }
        }
    }
}

/// Execute a start effect; returns whether recording actually began, so the
/// state machine can roll back its optimistic transition on failure, along
/// with whatever follow-stream session `action.start` allocated (`None` if
/// its mode's publication setting is off, or nothing began at all) — see
/// `on_start_result` for how the latter reaches `Stage`.
///
/// `publication_enabled` is passed straight through to `action.start` — see
/// `Effect::Start`'s doc comment for what `Some`/`None` mean here.
fn start(
    app: &AppHandle,
    binding_id: &str,
    hotkey_string: &str,
    publication_enabled: Option<bool>,
) -> (bool, Option<u64>) {
    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return (false, None);
    };
    let publication_session = action.start(app, binding_id, hotkey_string, publication_enabled);
    let recording = app
        .try_state::<Arc<AudioRecordingManager>>()
        .is_some_and(|a| a.is_recording());
    if !recording {
        debug!("Start for '{binding_id}' did not begin recording; staying idle");
    }
    (recording, publication_session)
}

fn stop(app: &AppHandle, binding_id: &str, hotkey_string: &str, publication_session: Option<u64>) {
    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    action.stop(app, binding_id, hotkey_string, publication_session);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds the `Stage::Recording` these tests expect right after a plain
    /// `begin_recording` -- `mode` derived the same way production does, and
    /// `publication_session` unknown (`None`) because none of these tests
    /// take it through `on_start_result`.
    fn recording_stage(binding_id: &str) -> Stage {
        Stage::Recording {
            binding_id: binding_id.to_string(),
            mode: mode::mode_for_binding(binding_id),
            publication_enabled: None,
            publication_session: None,
        }
    }

    /// See `recording_stage`; the `Stage::Processing` counterpart these tests
    /// reach via `begin_processing` from a `Recording` stage that itself
    /// never had a session recorded onto it.
    fn processing_stage(binding_id: &str) -> Stage {
        Stage::Processing {
            binding_id: binding_id.to_string(),
            mode: mode::mode_for_binding(binding_id),
            publication_enabled: None,
            publication_session: None,
        }
    }

    #[test]
    fn is_transcribe_binding_recognises_meeting_and_dictation_bindings() {
        assert!(is_transcribe_binding("transcribe"));
        assert!(is_transcribe_binding("transcribe_with_post_process"));
        assert!(is_transcribe_binding("dictate"));
        assert!(is_transcribe_binding("dictate_with_post_process"));
        assert!(is_transcribe_binding("assisted_notes"));
        assert!(is_transcribe_binding("assisted_notes_with_post_process"));
        assert!(!is_transcribe_binding("cancel"));
        assert!(!is_transcribe_binding("test"));
    }

    #[test]
    fn push_to_talk_release_while_recording_defers_release() {
        assert_eq!(
            classify_ptt_event(None, false, true, "transcribe", Some("transcribe")),
            PttAction::DeferRelease
        );
    }

    #[test]
    fn push_to_talk_press_matching_pending_release_cancels_release() {
        assert_eq!(
            classify_ptt_event(
                Some("transcribe"),
                true,
                true,
                "transcribe",
                Some("transcribe")
            ),
            PttAction::CancelRelease
        );
    }

    #[test]
    fn toggle_mode_press_and_release_pass_through() {
        assert_eq!(
            classify_ptt_event(
                Some("transcribe"),
                true,
                false,
                "transcribe",
                Some("transcribe")
            ),
            PttAction::Passthrough
        );
        assert_eq!(
            classify_ptt_event(None, false, false, "transcribe", Some("transcribe")),
            PttAction::Passthrough
        );
    }

    #[test]
    fn press_for_different_binding_than_pending_release_passes_through() {
        assert_eq!(
            classify_ptt_event(
                Some("transcribe"),
                true,
                true,
                "transcribe_with_post_process",
                Some("transcribe")
            ),
            PttAction::Passthrough
        );
    }

    #[test]
    fn press_matching_pending_release_cancels_without_recording_state() {
        assert_eq!(
            classify_ptt_event(Some("transcribe"), true, true, "transcribe", None),
            PttAction::CancelRelease
        );
    }

    // ---------------------------------------------------------------------
    // Busy-pipeline input classification.
    //
    // Toggle-style triggers (SIGUSR2, CLI flags, pedals that signal on both
    // edges) flip state on every edge. Dropping a press that arrives while
    // the previous pipeline is still processing desyncs the parity: the next
    // edge then starts a recording no one will stop, leaving the overlay
    // waiting for input with the button long released.
    // ---------------------------------------------------------------------

    #[test]
    fn toggle_press_during_processing_remembers_start() {
        assert_eq!(
            classify_busy_input(true, ShortcutActivation::Toggle, None),
            BusyAction::Remember
        );
    }

    #[test]
    fn second_toggle_press_during_processing_forgets_press() {
        assert_eq!(
            classify_busy_input(true, ShortcutActivation::Toggle, Some(Remembered::Locked)),
            BusyAction::Forget
        );
    }

    #[test]
    fn toggle_release_during_processing_is_ignored() {
        assert_eq!(
            classify_busy_input(false, ShortcutActivation::Toggle, None),
            BusyAction::Ignore
        );
        assert_eq!(
            classify_busy_input(false, ShortcutActivation::Toggle, Some(Remembered::Locked)),
            BusyAction::Ignore
        );
    }

    #[test]
    fn hold_modes_classify_busy_inputs_by_pending_state() {
        let cases = [
            (true, None, BusyAction::Remember),
            (true, Some(Remembered::Held), BusyAction::Ignore),
            (true, Some(Remembered::Locked), BusyAction::Forget),
            (false, None, BusyAction::Ignore),
            (false, Some(Remembered::Held), BusyAction::Ignore),
            (false, Some(Remembered::Locked), BusyAction::Ignore),
        ];

        for mode in [
            ShortcutActivation::PushToTalk,
            ShortcutActivation::HoldOrToggle,
        ] {
            for (is_pressed, remembered, expected) in cases {
                assert_eq!(classify_busy_input(is_pressed, mode, remembered), expected);
            }
        }
    }

    /// Toggle parity across a busy window: an odd number of presses remembers
    /// one start, each further press flips the remembered press off/on again.
    #[test]
    fn toggle_presses_alternate_remember_and_forget_while_busy() {
        let mut remembered = None;
        for expected in [
            BusyAction::Remember,
            BusyAction::Forget,
            BusyAction::Remember,
        ] {
            let action = classify_busy_input(true, ShortcutActivation::Toggle, remembered);
            assert_eq!(action, expected);
            remembered = (action == BusyAction::Remember).then_some(Remembered::Locked);
        }
        assert!(remembered.is_some());
    }

    // ---------------------------------------------------------------------
    // Sequence-level regression coverage for issue #1539.
    //
    // Under X11 key auto-repeat, holding a push-to-talk key does not emit one
    // long press. It emits the initial press followed by a stream of
    // synthesized release/press pairs, then a single genuine release on key-up.
    // Before the fix, every synthesized release passed straight through and
    // stopped recording, so holding the key "rapidly toggled" recording on and
    // off. The fix defers each release for a short grace window and cancels it
    // when the matching auto-repeat press arrives.
    //
    // The unit tests above assert the classifiers in isolation. The harness
    // below drives the real `CoordinatorState` through whole event sequences
    // — the same `on_input` / `on_grace_expired` handlers the coordinator
    // thread runs — so a burst can be exercised deterministically without a
    // Tauri AppHandle or real timers, and the tests can never drift from the
    // production transitions.
    // ---------------------------------------------------------------------

    const BINDING: &str = "transcribe";

    #[derive(Clone, Copy)]
    enum Ev {
        /// A key-down event (real initial press or a synthesized auto-repeat press).
        Press,
        /// A key-up event (synthesized auto-repeat release or the genuine key-up).
        Release,
        /// The `RELEASE_GRACE` window elapsed with no cancelling press arriving.
        Grace,
    }

    struct DriveResult {
        starts: u32,
        stops: u32,
        stage: Stage,
    }

    fn ptt_input(is_pressed: bool) -> InputEvent {
        InputEvent {
            binding_id: BINDING.to_string(),
            hotkey_string: BINDING.to_string(),
            is_pressed,
            mode: ShortcutActivation::PushToTalk,
            hold_threshold: Duration::ZERO,
            external: false,
            received_at: Instant::now(),
        }
    }

    /// Feeds an event sequence to a real [`CoordinatorState`] the way the
    /// coordinator thread would; effects are counted instead of executed.
    fn drive(events: &[Ev]) -> DriveResult {
        let mut state = CoordinatorState::new();
        let mut clock = Instant::now();
        let mut starts = 0u32;
        let mut stops = 0u32;

        for ev in events {
            // Auto-repeat events arrive a few ms apart, well inside DEBOUNCE.
            clock += Duration::from_millis(5);

            let effect = match ev {
                Ev::Grace => state.on_grace_expired(),
                Ev::Press | Ev::Release => {
                    state.on_input(ptt_input(matches!(ev, Ev::Press)), clock)
                }
            };
            match effect {
                Some(Effect::Start { .. }) => starts += 1,
                Some(Effect::Stop { .. }) => stops += 1,
                None => {}
            }
        }

        DriveResult {
            starts,
            stops,
            stage: state.stage,
        }
    }

    /// Initial press plus several synthesized release/press pairs, as X11 emits
    /// while a push-to-talk key is held down.
    fn autorepeat_burst() -> Vec<Ev> {
        let mut events = vec![Ev::Press];
        for _ in 0..6 {
            events.push(Ev::Release);
            events.push(Ev::Press);
        }
        events
    }

    /// Regression for #1539: a burst of X11 auto-repeat release/press pairs must
    /// not stop recording. Before the fix the first synthesized release stopped
    /// recording immediately (stops == 1, stage left Recording), which produced
    /// the rapid on/off toggling. With the fix the releases are coalesced and
    /// recording stays continuously active for the whole burst.
    #[test]
    fn x11_autorepeat_burst_does_not_toggle_recording() {
        let result = drive(&autorepeat_burst());
        assert_eq!(result.starts, 1, "recording should start exactly once");
        assert_eq!(
            result.stops, 0,
            "synthesized auto-repeat releases must not stop recording mid-burst"
        );
        assert_eq!(
            result.stage,
            recording_stage(BINDING),
            "recording must remain active across the entire auto-repeat burst"
        );
    }

    /// Complements the burst test: once the key is genuinely released and the
    /// grace window elapses with no re-press, recording stops exactly once. This
    /// proves the debounce only coalesces synthesized releases and does not wedge
    /// the coordinator or swallow the real key-up.
    #[test]
    fn genuine_release_after_grace_stops_recording_once() {
        let mut events = autorepeat_burst();
        events.push(Ev::Release); // genuine key-up
        events.push(Ev::Grace); // grace window elapses, no cancelling press
        let result = drive(&events);
        assert_eq!(result.starts, 1, "recording should start exactly once");
        assert_eq!(
            result.stops, 1,
            "a genuine release should stop recording exactly once"
        );
        assert_eq!(result.stage, processing_stage(BINDING));
    }

    // ---------------------------------------------------------------------
    // Sequence-level coverage of the busy-pipeline and cancel paths, driven
    // through the real machine.
    // ---------------------------------------------------------------------

    /// PTT press while the pipeline is busy is remembered and starts recording
    /// once the pipeline drains.
    #[test]
    fn press_during_processing_starts_after_drain() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();

        let effect = state.on_input(ptt_input(true), now);
        assert!(matches!(effect, Some(Effect::Start { .. })));

        let effect = state.on_input(ptt_input(false), now + Duration::from_millis(100));
        assert!(effect.is_none(), "release should be deferred, not fired");

        let effect = state.on_grace_expired();
        assert!(matches!(effect, Some(Effect::Stop { .. })));

        let effect = state.on_input(ptt_input(true), now + Duration::from_millis(200));
        assert!(effect.is_none(), "busy pipeline must remember, not start");

        let effect = state.on_processing_finished();
        assert!(
            matches!(effect, Some(Effect::Start { .. })),
            "remembered press should start once the pipeline drains"
        );
    }

    /// Two toggle presses inside one busy window net to no-op: nothing starts
    /// when the pipeline drains (toggle parity).
    #[test]
    fn toggle_presses_during_processing_net_noop_after_drain() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();

        let effect = state.on_input(ptt_input(true), now);
        assert!(matches!(effect, Some(Effect::Start { .. })));
        let effect = state.on_input(ptt_input(false), now + Duration::from_millis(100));
        assert!(effect.is_none());
        let effect = state.on_grace_expired();
        assert!(matches!(effect, Some(Effect::Stop { .. })));

        let toggle = |state: &mut CoordinatorState, at: Instant| {
            state.on_input(
                InputEvent {
                    binding_id: BINDING.to_string(),
                    hotkey_string: BINDING.to_string(),
                    is_pressed: true,
                    mode: ShortcutActivation::Toggle,
                    hold_threshold: Duration::ZERO,
                    external: true,
                    received_at: at,
                },
                at,
            )
        };

        let effect = toggle(&mut state, now + Duration::from_millis(200));
        assert!(effect.is_none());
        let effect = toggle(&mut state, now + Duration::from_millis(300));
        assert!(effect.is_none());

        let effect = state.on_processing_finished();
        assert!(
            effect.is_none(),
            "even number of busy toggle presses must not start recording"
        );
        assert_eq!(state.stage, Stage::Idle);
    }

    /// Cancel while processing abandons a remembered press: the pipeline drains
    /// to idle and nothing starts.
    #[test]
    fn cancel_during_processing_drops_remembered_press() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();

        let effect = state.on_input(ptt_input(true), now);
        assert!(matches!(effect, Some(Effect::Start { .. })));
        let effect = state.on_input(ptt_input(false), now + Duration::from_millis(100));
        assert!(effect.is_none());
        let effect = state.on_grace_expired();
        assert!(matches!(effect, Some(Effect::Stop { .. })));

        let effect = state.on_input(ptt_input(true), now + Duration::from_millis(200));
        assert!(effect.is_none());

        state.on_cancel(false);
        assert_eq!(
            state.stage,
            processing_stage(BINDING),
            "cancel must not reset mid-processing — the pipeline still finishes"
        );

        let effect = state.on_processing_finished();
        assert!(
            effect.is_none(),
            "cancelled session must not spawn a deferred recording"
        );
        assert_eq!(state.stage, Stage::Idle);
    }

    fn toggle_input(external: bool) -> InputEvent {
        toggle_input_for(BINDING, external)
    }

    fn toggle_input_for(binding_id: &str, external: bool) -> InputEvent {
        InputEvent {
            binding_id: binding_id.to_string(),
            hotkey_string: binding_id.to_string(),
            is_pressed: true,
            mode: ShortcutActivation::Toggle,
            hold_threshold: Duration::ZERO,
            external,
            received_at: Instant::now(),
        }
    }

    /// Start and stop one toggle recording so the machine sits in `Processing`.
    fn drive_into_processing(state: &mut CoordinatorState, now: Instant) {
        let effect = state.on_input(toggle_input(true), now);
        assert!(matches!(effect, Some(Effect::Start { .. })));
        let effect = state.on_input(toggle_input(true), now + Duration::from_millis(100));
        assert!(matches!(effect, Some(Effect::Stop { .. })));
        assert_eq!(state.stage, processing_stage(BINDING));
    }

    const OTHER_BINDING: &str = "transcribe_with_post_process";

    /// Only one press can be pending. Once a binding has claimed it, a toggle
    /// for a different binding is ignored (as it is while recording) instead of
    /// replacing the remembered press, so the pending binding's parity holds:
    /// two transcribe toggles still net to no-op.
    #[test]
    fn different_binding_does_not_replace_pending_press() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();
        drive_into_processing(&mut state, now);

        let at = |ms| now + Duration::from_millis(ms);
        assert!(state.on_input(toggle_input(true), at(200)).is_none());
        assert!(state
            .on_input(toggle_input_for(OTHER_BINDING, true), at(300))
            .is_none());
        assert!(state.on_input(toggle_input(true), at(400)).is_none());

        let effect = state.on_processing_finished();
        assert!(
            effect.is_none(),
            "two transcribe toggles net to no-op; the ignored post-process toggle must not start"
        );
        assert_eq!(state.stage, Stage::Idle);
    }

    /// The binding that claimed the pending press is the one that starts on
    /// drain, regardless of other bindings toggled in between.
    #[test]
    fn drain_starts_the_pending_binding_not_a_later_one() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();
        drive_into_processing(&mut state, now);

        let at = |ms| now + Duration::from_millis(ms);
        assert!(state.on_input(toggle_input(true), at(200)).is_none());
        assert!(state
            .on_input(toggle_input_for(OTHER_BINDING, true), at(300))
            .is_none());

        match state.on_processing_finished() {
            Some(Effect::Start { binding_id, .. }) => assert_eq!(binding_id, BINDING),
            other => panic!("expected Start for '{BINDING}', got {other:?}"),
        }
    }

    /// The hotkey/PTT path has no pre-decided publication value to carry --
    /// `actions.rs` resolves `follow_stream_enabled` itself, exactly as
    /// before this field existed on `Effect::Start`. Only
    /// `decide_explicit_capture` ever has an earlier decision to hand down
    /// (see `explicit_start_effect_carries_the_resolved_publication_enabled_value`
    /// below).
    #[test]
    fn hotkey_start_carries_no_pre_decided_publication_value() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();
        match state.on_input(toggle_input(true), now) {
            Some(Effect::Start {
                publication_enabled,
                ..
            }) => assert_eq!(publication_enabled, None),
            other => panic!("expected Start effect, got {other:?}"),
        }
    }

    /// A press remembered while the pipeline was busy and replayed once it
    /// drains is still the hotkey/PTT path -- `on_processing_finished` must
    /// carry `None` too, not silently inherit whatever value some earlier
    /// capture happened to have.
    #[test]
    fn drained_pending_press_carries_no_pre_decided_publication_value() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();
        drive_into_processing(&mut state, now);
        assert!(state
            .on_input(toggle_input(true), now + Duration::from_millis(200))
            .is_none());

        match state.on_processing_finished() {
            Some(Effect::Start {
                publication_enabled,
                ..
            }) => assert_eq!(publication_enabled, None),
            other => panic!("expected Start effect, got {other:?}"),
        }
    }

    /// External triggers fire on every edge by design (e.g. SIGUSR2 sent on
    /// both key press and release). Two edges inside the debounce window must
    /// both be honoured, or the parity desyncs and recording wedges on.
    #[test]
    fn external_edges_inside_debounce_window_are_not_dropped() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();

        let effect = state.on_input(toggle_input(true), now);
        assert!(matches!(effect, Some(Effect::Start { .. })));

        let effect = state.on_input(toggle_input(true), now + Duration::from_millis(5));
        assert!(
            matches!(effect, Some(Effect::Stop { .. })),
            "second external edge inside DEBOUNCE must stop the recording"
        );
        assert_eq!(state.stage, processing_stage(BINDING));
    }

    /// Physical keyboard presses keep the debounce: a repeat inside the window
    /// is still dropped and recording stays active.
    #[test]
    fn keyboard_press_inside_debounce_window_is_still_dropped() {
        let mut state = CoordinatorState::new();
        let now = Instant::now();

        let effect = state.on_input(toggle_input(false), now);
        assert!(matches!(effect, Some(Effect::Start { .. })));

        let effect = state.on_input(toggle_input(false), now + Duration::from_millis(5));
        assert!(
            effect.is_none(),
            "keyboard repeat inside DEBOUNCE must be debounced"
        );
        assert_eq!(state.stage, recording_stage(BINDING));
    }

    /// If the start effect fails to begin recording (e.g. microphone access
    /// denied), the optimistic transition rolls back to idle.
    #[test]
    fn failed_start_rolls_back_to_idle() {
        let mut state = CoordinatorState::new();

        let effect = state.on_input(ptt_input(true), Instant::now());
        assert!(matches!(effect, Some(Effect::Start { .. })));

        let orphaned = state.on_start_result(BINDING, false, None);
        assert_eq!(state.stage, Stage::Idle);
        assert_eq!(
            orphaned, None,
            "no session was ever allocated, so there is nothing to terminate"
        );
    }

    /// A concurrent cancel can stop the recorder and still let `hub.begin()`
    /// allocate a session for this same, now-dead start (`action.start()`
    /// starts the recorder before calling `hub.begin()`; see actions.rs).
    /// `on_start_result` must hand that session id back to its caller
    /// instead of silently discarding it on rollback -- `run_effect` is what
    /// actually terminates it (see its own doc comment), but this pins the
    /// pure decision that makes that possible: the id must survive the
    /// rollback path.
    #[test]
    fn start_result_with_no_recording_but_an_allocated_session_reports_it_for_termination() {
        let mut state = CoordinatorState::new();

        let effect = state.on_input(ptt_input(true), Instant::now());
        assert!(matches!(effect, Some(Effect::Start { .. })));

        let orphaned = state.on_start_result(BINDING, false, Some(9));
        assert_eq!(state.stage, Stage::Idle);
        assert_eq!(
            orphaned,
            Some(9),
            "a session hub.begin() allocated for a start that never actually \
             began recording must be reported so the caller can terminate it"
        );
    }

    /// A successful start folds the session `hub.begin()` allocated onto the
    /// already-`Recording` `Stage` -- it isn't known at `begin_recording`
    /// time, since `hub.begin()` runs inside the `Effect::Start` this call
    /// reports on, not before it.
    #[test]
    fn successful_start_result_records_its_publication_session_in_stage() {
        let mut state = CoordinatorState::new();

        let effect = state.on_input(ptt_input(true), Instant::now());
        assert!(matches!(effect, Some(Effect::Start { .. })));
        assert_eq!(
            state.stage,
            recording_stage(BINDING),
            "publication_session starts unknown -- hub.begin() hasn't run yet"
        );

        state.on_start_result(BINDING, true, Some(42));
        assert_eq!(
            state.stage,
            Stage::Recording {
                binding_id: BINDING.to_string(),
                mode: mode::mode_for_binding(BINDING),
                publication_enabled: None,
                publication_session: Some(42),
            },
            "the session hub.begin() allocated must land on the active Stage"
        );
    }

    /// Pins the core Step-2 guarantee: the session `Stage::Recording` is
    /// carrying travels into the `Stop` effect (and `Stage::Processing`)
    /// explicitly, rather than the stop path having to read it from anywhere
    /// else -- there is no other source left to read it from.
    #[test]
    fn stopping_carries_the_recorded_publication_session_into_the_stop_effect() {
        let mut state = CoordinatorState::new();
        state.on_input(ptt_input(true), Instant::now());
        state.on_start_result(BINDING, true, Some(7));

        let effect = state.on_input(
            ptt_input(false),
            Instant::now() + Duration::from_millis(100),
        );
        assert!(effect.is_none(), "release should be deferred, not fired");
        let effect = state.on_grace_expired();

        match effect {
            Some(Effect::Stop {
                publication_session,
                ..
            }) => {
                assert_eq!(publication_session, Some(7));
            }
            other => panic!("expected Stop effect, got {other:?}"),
        }
        assert_eq!(
            state.stage,
            Stage::Processing {
                binding_id: BINDING.to_string(),
                mode: mode::mode_for_binding(BINDING),
                publication_enabled: None,
                publication_session: Some(7),
            }
        );
    }

    // -------------------------------------------------------------------
    // Explicit `--start-assisted-notes` / `--stop-assisted-notes`.
    //
    // Regression coverage for the decide-then-toggle race: the old
    // `handle_explicit_assisted_notes_command` read capture state from
    // outside the coordinator thread, decided, and only then forwarded a
    // toggle press. Two retries could both observe `Idle` and the first
    // would start what the second then stopped. `decide_explicit_capture`
    // closes this by classifying `Stage` and mutating it in the same call,
    // so a second call always sees the first one's already-applied
    // transition -- exactly the atomicity a real two-command sequence gets
    // from being processed by one thread pulling off one channel.
    // -------------------------------------------------------------------

    const ASSISTED_NOTES: &str = "assisted_notes";
    const MEETING: &str = "transcribe";
    const ASSISTED_NOTES_WITH_POST_PROCESS: &str = "assisted_notes_with_post_process";

    #[test]
    fn two_consecutive_explicit_starts_leave_exactly_one_capture_running() {
        let mut state = CoordinatorState::new();

        let first = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert!(
            matches!(first, ExplicitOutcome::Effect(Effect::Start { .. })),
            "first start must forward"
        );
        assert_eq!(
            state.stage,
            Stage::Recording {
                binding_id: ASSISTED_NOTES.to_string(),
                mode: Mode::AssistedNotes,
                publication_enabled: Some(true),
                publication_session: None,
            }
        );

        // The retry: unlike the removed external-snapshot path, this call
        // observes the `Stage` the first call already set, not a stale
        // "idle" read before it. It must NoOp, never forward a second Start
        // (which would toggle the capture back off) or a Stop.
        let second = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(
            second,
            ExplicitOutcome::NoOp,
            "retried start must be a no-op"
        );
        assert_eq!(
            state.stage,
            Stage::Recording {
                binding_id: ASSISTED_NOTES.to_string(),
                mode: Mode::AssistedNotes,
                publication_enabled: Some(true),
                publication_session: None,
            },
            "the capture started by the first call must still be the one running"
        );
    }

    /// The whole point of `--start-transcription`/`--stop-transcription`:
    /// Meeting reaches exactly the same decision path Assisted Notes already
    /// used, with nothing mode-specific left in it. `decide_explicit_capture`
    /// derives the mode from the binding id, so the only thing that made this
    /// assisted-notes-only was the absence of a CLI flag that could deliver
    /// the command.
    #[test]
    fn explicit_start_then_stop_drives_the_meeting_binding_the_same_way() {
        let mut state = CoordinatorState::new();

        let started = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            MEETING,
            true,
            true,
            Mode::Meeting,
        );
        assert!(
            matches!(started, ExplicitOutcome::Effect(Effect::Start { .. })),
            "an explicit meeting start must forward"
        );
        assert_eq!(
            state.stage,
            Stage::Recording {
                binding_id: MEETING.to_string(),
                mode: Mode::Meeting,
                publication_enabled: Some(true),
                publication_session: None,
            }
        );

        // The retry that a toggle could never survive.
        let retried = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            MEETING,
            true,
            true,
            Mode::Meeting,
        );
        assert_eq!(
            retried,
            ExplicitOutcome::NoOp,
            "a retried meeting start must be a no-op, not a toggle-off"
        );

        let stopped = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            MEETING,
            true,
            true,
            Mode::Meeting,
        );
        assert!(
            matches!(stopped, ExplicitOutcome::Effect(Effect::Stop { .. })),
            "an explicit meeting stop must forward"
        );

        // And the stop is idempotent too -- the failure that made a
        // toggle-driven stop start a fresh recording instead.
        let stopped_again = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            MEETING,
            true,
            true,
            Mode::Meeting,
        );
        assert_eq!(
            stopped_again,
            ExplicitOutcome::NoOp,
            "a retried meeting stop must never start a recording"
        );
    }

    /// A meeting stop must not be refused for a mode that has no on/off
    /// switch -- and a start must not be either. `mode::enabled` is what
    /// guarantees `mode_enabled` is `true` for Meeting; this pins the
    /// behaviour that depends on it.
    #[test]
    fn explicit_meeting_start_is_never_refused_as_mode_disabled() {
        let mut state = CoordinatorState::new();
        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            MEETING,
            mode::enabled(&crate::settings::get_default_settings(), Mode::Meeting),
            true,
            Mode::Meeting,
        );
        assert!(
            matches!(outcome, ExplicitOutcome::Effect(Effect::Start { .. })),
            "meeting has no enable switch, so its start can never be ModeDisabled"
        );
    }

    /// `decide_explicit_capture`'s Forward+Start outcome carries the exact
    /// `publication_enabled` value it was given -- the same one it already
    /// fed to `capture_command::decide` to decide whether to forward the
    /// command at all -- onto `Effect::Start`, rather than leaving
    /// `actions.rs` to resolve it again later. See `Effect::Start`'s doc
    /// comment for the two-reads-on-one-thread bug this closes: a start
    /// forwarded on one read of the publication setting whose `hub.begin()`
    /// gate then silently disagreed with a second, later read of the same
    /// setting, leaving a real capture with no `begin` any follower could
    /// ever observe.
    #[test]
    fn explicit_start_effect_carries_the_resolved_publication_enabled_value() {
        let mut state = CoordinatorState::new();

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );

        match outcome {
            ExplicitOutcome::Effect(Effect::Start {
                publication_enabled,
                ..
            }) => assert_eq!(publication_enabled, Some(true)),
            other => panic!("expected Start effect, got {other:?}"),
        }
    }

    #[test]
    fn two_consecutive_explicit_stops_are_a_safe_noop() {
        let mut state = CoordinatorState::new();

        let first = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(first, ExplicitOutcome::NoOp, "nothing is capturing to stop");
        assert_eq!(state.stage, Stage::Idle);

        let second = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(second, ExplicitOutcome::NoOp);
        assert_eq!(state.stage, Stage::Idle);
    }

    /// A capture actually started (e.g. by the plain binding) and then
    /// stopped by an explicit stop must transition to `Processing`, and a
    /// second explicit stop right after must find nothing left to stop.
    #[test]
    fn explicit_stop_after_explicit_start_then_a_second_stop_is_a_noop() {
        let mut state = CoordinatorState::new();

        let started = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert!(matches!(
            started,
            ExplicitOutcome::Effect(Effect::Start { .. })
        ));

        let stopped = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        match stopped {
            ExplicitOutcome::Effect(Effect::Stop { binding_id, .. }) => {
                assert_eq!(binding_id, ASSISTED_NOTES);
            }
            other => panic!("expected Stop effect, got {other:?}"),
        }
        assert_eq!(
            state.stage,
            Stage::Processing {
                binding_id: ASSISTED_NOTES.to_string(),
                mode: Mode::AssistedNotes,
                publication_enabled: Some(true),
                publication_session: None,
            }
        );

        // decide() still sees `Capturing(AssistedNotes)` here (Processing
        // hasn't drained; see `capture_state_for_decision`), but there is no
        // live binding left, so this must resolve to NoOp rather than firing
        // a second Stop effect.
        let second_stop = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(second_stop, ExplicitOutcome::NoOp);
        assert_eq!(
            state.stage,
            Stage::Processing {
                binding_id: ASSISTED_NOTES.to_string(),
                mode: Mode::AssistedNotes,
                publication_enabled: Some(true),
                publication_session: None,
            }
        );
    }

    /// A stop must target whichever binding is actually recording, not the
    /// canonical one passed in -- the `_with_post_process` variant differs
    /// in whether the finished transcript gets post-processed, and stopping
    /// the wrong binding would silently drop that step.
    #[test]
    fn explicit_stop_targets_the_actually_running_post_process_binding() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES_WITH_POST_PROCESS.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        match outcome {
            ExplicitOutcome::Effect(Effect::Stop { binding_id, .. }) => {
                assert_eq!(binding_id, ASSISTED_NOTES_WITH_POST_PROCESS);
            }
            other => panic!("expected Stop effect, got {other:?}"),
        }
    }

    /// An explicit start arriving while a *different* mode's pipeline is
    /// still draining (`Stage::Processing`) must be refused as busy, not
    /// forwarded -- forwarding here would land a second `Stage::Recording`
    /// that `on_processing_finished` would later stomp back to `Idle` when
    /// the first pipeline drains (see `capture_state_for_decision`).
    #[test]
    fn explicit_start_is_refused_while_a_different_mode_is_processing() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            "transcribe".to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing("transcribe".to_string(), "keyboard".to_string());
        assert_eq!(state.stage, processing_stage("transcribe"));

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::Meeting,
        );
        assert_eq!(
            outcome,
            ExplicitOutcome::Refuse(capture_command::RefusalReason::Busy)
        );
        assert_eq!(
            state.stage,
            processing_stage("transcribe"),
            "a refused start must not touch the in-flight pipeline's stage"
        );
    }

    /// Same window, but the mode already recorded is the one being
    /// re-started. This must refuse, not `NoOp`: the mic behind this
    /// `Processing` window is already closed (see `capture_state_for_decision`'s
    /// doc comment), so a `NoOp` here would report success while starting
    /// nothing — the pipeline then drains to `Idle` on its own and no
    /// capture is ever (re)started, with no observable record of that
    /// happening.
    #[test]
    fn explicit_start_while_the_same_mode_is_processing_is_refused_as_busy() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing(ASSISTED_NOTES.to_string(), "keyboard".to_string());
        assert_eq!(state.stage, processing_stage(ASSISTED_NOTES));

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(
            outcome,
            ExplicitOutcome::Refuse(capture_command::RefusalReason::Busy)
        );
        assert_eq!(
            state.stage,
            processing_stage(ASSISTED_NOTES),
            "a refused start must not touch the in-flight pipeline's stage"
        );
    }

    /// Stopping during `Processing` for the same mode, unlike starting, is
    /// still a safe `NoOp`: the capture already stopped (that is what
    /// `Processing` means), so there is nothing left for a second stop to
    /// do, and reporting that as success does not hide any missed effect.
    #[test]
    fn explicit_stop_while_the_same_mode_is_processing_is_a_noop() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing(ASSISTED_NOTES.to_string(), "keyboard".to_string());
        assert_eq!(state.stage, processing_stage(ASSISTED_NOTES));

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);
        assert_eq!(state.stage, processing_stage(ASSISTED_NOTES));
    }

    /// Stopping during `Processing` for a *different* mode must likewise be
    /// a `NoOp` and must not touch the in-flight pipeline's stage.
    #[test]
    fn explicit_stop_while_a_different_mode_is_processing_is_a_noop() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            "transcribe".to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing("transcribe".to_string(), "keyboard".to_string());
        assert_eq!(state.stage, processing_stage("transcribe"));

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            // `processing_mode` mirrors the active capture, not the command's
            // requested mode. Production reads Meeting here from the active
            // mode cell for this `transcribe` stage.
            Mode::Meeting,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);
        assert_eq!(
            state.stage,
            processing_stage("transcribe"),
            "a stop for a mode that isn't running must not touch the in-flight pipeline's stage"
        );
    }

    #[test]
    fn explicit_start_is_refused_when_the_mode_is_disabled() {
        let mut state = CoordinatorState::new();

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            false,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(
            outcome,
            ExplicitOutcome::Refuse(capture_command::RefusalReason::ModeDisabled)
        );
        assert_eq!(state.stage, Stage::Idle);
    }

    /// The bug this change fixes: the mode can be enabled
    /// (`assisted_notes.enabled`) while its own `--follow-stream`
    /// publication toggle (`assisted_notes.follow_stream_enabled`) is off --
    /// a different setting `actions.rs` gates `hub.begin` on. Forwarding
    /// here would start a real capture that publishes no `begin`, leaving a
    /// follower with no way to observe it, so this must refuse instead, and
    /// must leave `Stage` exactly as it was.
    #[test]
    fn explicit_start_is_refused_when_publication_is_disabled_even_though_the_mode_is_enabled() {
        let mut state = CoordinatorState::new();

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            false,
            Mode::AssistedNotes,
        );
        assert_eq!(
            outcome,
            ExplicitOutcome::Refuse(capture_command::RefusalReason::PublicationDisabled)
        );
        assert_eq!(state.stage, Stage::Idle);
    }

    /// Unlike Start, a Stop must not be gated on `publication_enabled` --
    /// same rule as `mode_enabled` above it (see `capture_command::decide`'s
    /// own comment on its `Stop` arm). A running capture must always be
    /// stoppable even if its publication toggle no longer describes it.
    #[test]
    fn explicit_stop_is_not_refused_when_publication_is_disabled() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        assert_eq!(state.stage, recording_stage(ASSISTED_NOTES));

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            false,
            Mode::AssistedNotes,
        );
        assert!(
            matches!(outcome, ExplicitOutcome::Effect(Effect::Stop { .. })),
            "a stop must still forward while publication is disabled"
        );
        assert_eq!(state.stage, processing_stage(ASSISTED_NOTES));
    }

    // -------------------------------------------------------------------
    // An explicit command must leave behind no deferred input that
    // contradicts the outcome it just reported -- otherwise a
    // `pending_press`/`pending_release` left over from before the command
    // arrived can fire afterwards and flip the capture the other way,
    // silently contradicting what the caller was just told.
    // -------------------------------------------------------------------

    /// A press for the same mode arrived while the pipeline was still
    /// draining (`pending_press`, set the way `on_input`'s busy branch would
    /// set it). An explicit stop arriving in that same window reports
    /// "stopped"/"already stopped" -- so the remembered press must not
    /// survive to start a capture once the pipeline finishes draining.
    #[test]
    fn explicit_stop_during_processing_clears_a_same_mode_pending_press() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing(ASSISTED_NOTES.to_string(), "keyboard".to_string());
        state.pending_press = Some(PendingPress {
            binding_id: ASSISTED_NOTES.to_string(),
            hotkey_string: "keyboard".to_string(),
            // Held, as a push-to-talk key-down remembered while busy would be.
            pressed_at: Instant::now(),
            locked: false,
        });

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);
        assert!(
            state.pending_press.is_none(),
            "an explicit stop must clear a same-mode remembered press, or \
             the pipeline draining afterwards starts a capture the caller \
             was just told is stopped"
        );

        let effect = state.on_processing_finished();
        assert!(
            effect.is_none(),
            "the cleared press must not start a capture once the pipeline drains"
        );
    }

    /// Same setup, but the remembered press belongs to a *different* mode
    /// than the one the stop targets -- it must survive untouched.
    #[test]
    fn explicit_stop_leaves_a_different_mode_pending_press_untouched() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            "transcribe".to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing("transcribe".to_string(), "keyboard".to_string());
        state.pending_press = Some(PendingPress {
            binding_id: "transcribe".to_string(),
            hotkey_string: "keyboard".to_string(),
            // Held, as a push-to-talk key-down remembered while busy would be.
            pressed_at: Instant::now(),
            locked: false,
        });

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::Meeting,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);
        assert!(
            state.pending_press.is_some(),
            "a stop for one mode must not clear a different mode's remembered press"
        );

        let effect = state.on_processing_finished();
        assert!(
            matches!(effect, Some(Effect::Start { .. })),
            "the untouched press must still start its own mode's capture once its pipeline drains"
        );
    }

    /// A release for the same mode was deferred (`pending_release`, set the
    /// way a push-to-talk key-up would set it) while that mode was already
    /// recording. An explicit start arriving in that window reports
    /// "already running" -- so the deferred release must not survive to
    /// stop the capture once `RELEASE_GRACE` elapses.
    #[test]
    fn explicit_start_while_already_recording_clears_a_same_mode_pending_release() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.pending_release = Some(PendingRelease {
            binding_id: ASSISTED_NOTES.to_string(),
            hotkey_string: "keyboard".to_string(),
            deadline: Instant::now() + RELEASE_GRACE,
            released_at: Instant::now(),
            // Push-to-talk: every release stops.
            hold_threshold: Duration::ZERO,
        });

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);
        assert!(
            state.pending_release.is_none(),
            "an explicit start must clear a same-mode deferred release, or \
             the grace window expiring afterwards stops a capture the \
             caller was just told is running"
        );

        let effect = state.on_grace_expired();
        assert!(
            effect.is_none(),
            "the cleared release must not fire once its grace window elapses"
        );
    }

    /// An explicit start that finds its mode already recording from a held
    /// key reports "already running". The key's later release must not then
    /// stop it: the NoOp locks the capture the way a forwarded start is
    /// locked, so only an explicit stop or the next press ends it.
    #[test]
    fn explicit_start_locks_a_capture_already_running_from_a_held_key() {
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        let held = |is_pressed| InputEvent {
            binding_id: ASSISTED_NOTES.to_string(),
            hotkey_string: "keyboard".to_string(),
            is_pressed,
            mode: ShortcutActivation::PushToTalk,
            hold_threshold: Duration::ZERO,
            external: false,
            received_at: Instant::now(),
        };
        assert!(matches!(
            state.on_input(held(true), t0),
            Some(Effect::Start { .. })
        ));

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);

        assert!(state
            .on_input(held(false), t0 + Duration::from_secs(2))
            .is_none());
        assert!(state.on_grace_expired().is_none());
        assert!(
            matches!(state.stage, Stage::Recording { .. }),
            "the release must not stop a capture the caller was told is running"
        );

        // The next press still ends it, as for any locked capture.
        assert!(matches!(
            state.on_input(held(true), t0 + Duration::from_secs(3)),
            Some(Effect::Stop { .. })
        ));
    }

    /// Same setup, but the deferred release belongs to a *different* mode
    /// than the one the start targets -- it must survive untouched, and
    /// `grace_deadline()` must keep reporting it so the coordinator loop
    /// still wakes for it.
    #[test]
    fn explicit_start_leaves_a_different_mode_pending_release_untouched() {
        let mut state = CoordinatorState::new();
        let deadline = Instant::now() + RELEASE_GRACE;
        // Synthesised directly rather than driven through `on_input`: this
        // isolates `clear_contradicting_deferred_input`'s mode filter from
        // the (unrelated) question of how a release ordinarily comes to be
        // deferred alongside a *different* binding's `Stage`.
        state.pending_release = Some(PendingRelease {
            binding_id: "transcribe".to_string(),
            hotkey_string: "keyboard".to_string(),
            deadline,
            released_at: Instant::now(),
            // Push-to-talk: every release stops.
            hold_threshold: Duration::ZERO,
        });

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Start,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert!(matches!(
            outcome,
            ExplicitOutcome::Effect(Effect::Start { .. })
        ));
        assert!(
            state.pending_release.is_some(),
            "a start for one mode must not clear a different mode's deferred release"
        );
        assert_eq!(
            state.grace_deadline(),
            Some(deadline),
            "the untouched release must still drive the coordinator loop's recv_timeout"
        );
    }

    /// `assisted_notes` and `assisted_notes_with_post_process` are different
    /// binding ids for the same `Mode::AssistedNotes` -- a stop targeting
    /// the former must still clear a press remembered under the latter.
    #[test]
    fn explicit_stop_clears_a_pending_press_remembered_under_the_post_process_binding_id() {
        let mut state = CoordinatorState::new();
        state.begin_recording(
            ASSISTED_NOTES_WITH_POST_PROCESS.to_string(),
            "keyboard".to_string(),
            Instant::now(),
            false,
            None,
        );
        state.begin_processing(
            ASSISTED_NOTES_WITH_POST_PROCESS.to_string(),
            "keyboard".to_string(),
        );
        state.pending_press = Some(PendingPress {
            binding_id: ASSISTED_NOTES_WITH_POST_PROCESS.to_string(),
            hotkey_string: "keyboard".to_string(),
            // Held, as a push-to-talk key-down remembered while busy would be.
            pressed_at: Instant::now(),
            locked: false,
        });

        let outcome = decide_explicit_capture(
            &mut state,
            capture_command::ExplicitOp::Stop,
            ASSISTED_NOTES,
            true,
            true,
            Mode::AssistedNotes,
        );
        assert_eq!(outcome, ExplicitOutcome::NoOp);
        assert!(
            state.pending_press.is_none(),
            "assisted_notes and assisted_notes_with_post_process share \
             Mode::AssistedNotes -- a stop targeting one must clear a press \
             remembered under the other's binding id"
        );
    }

    // -------------------------------------------------------------------
    // `Command::SuppressPublication` is ordered with `Effect::Start` on the
    // coordinator queue (see the variant's doc comment). Its state mutation
    // is deliberately narrow: only the matching in-flight capture's resolved
    // publication bit changes. The first test pins that carry-forward through
    // Processing; the second pins that the public notification method sends
    // the mode needed to select the matching capture.
    // -------------------------------------------------------------------

    #[test]
    fn suppressing_publication_stays_false_when_recording_advances_to_processing() {
        let mut state = CoordinatorState::new();
        let binding_id = "transcribe";

        state.begin_recording(
            binding_id.into(),
            "Ctrl+Space".into(),
            Instant::now(),
            false,
            Some(true),
        );
        state.mark_publication_suppressed(FollowMode::Meeting);

        assert!(matches!(
            state.stage,
            Stage::Recording {
                publication_enabled: Some(false),
                ..
            }
        ));

        state.begin_processing(binding_id.into(), "Ctrl+Space".into());
        assert!(matches!(
            state.stage,
            Stage::Processing {
                publication_enabled: Some(false),
                ..
            }
        ));
    }

    #[test]
    fn notify_publication_suppressed_enqueues_a_suppress_publication_command() {
        let (tx, rx) = mpsc::channel();
        let coordinator = TranscriptionCoordinator { tx };

        assert!(
            coordinator.notify_publication_suppressed(FollowMode::Dictation),
            "the receiver is still alive, so the send must be reported as successful"
        );

        match rx.recv().expect("notify_publication_suppressed must send") {
            Command::SuppressPublication { mode } => {
                assert_eq!(mode, FollowMode::Dictation);
            }
            _ => panic!("expected Command::SuppressPublication"),
        }
    }

    /// `suppress_publication` (the free function three settings commands
    /// call) only falls back to calling `hub.suppress_if_active` directly
    /// when this reports failure -- see its own doc comment for the panicked-
    /// coordinator-thread scenario this exists to catch, where
    /// `try_state::<TranscriptionCoordinator>()` keeps succeeding forever
    /// after the loop behind it has already exited. Dropping `rx` here
    /// stands in for that: the `Sender` is still registered (this
    /// `TranscriptionCoordinator` still exists), but nothing will ever
    /// dequeue from it, exactly like a coordinator thread that panicked out
    /// of its `catch_unwind` loop.
    #[test]
    fn notify_publication_suppressed_reports_failure_once_the_receiver_is_dropped() {
        let (tx, rx) = mpsc::channel();
        let coordinator = TranscriptionCoordinator { tx };
        drop(rx);

        assert!(
            !coordinator.notify_publication_suppressed(FollowMode::Dictation),
            "the receiver is gone, so the send must be reported as failed"
        );
    }

    // ---------------------------------------------------------------------
    // Hold-or-toggle (the combined mode from #147) and the two legacy modes,
    // driven through the real machine on a synthetic clock. Recording starts
    // on key-down in every mode; the tests pin how each mode ends it.
    // ---------------------------------------------------------------------

    const HOLD_THRESHOLD: Duration = Duration::from_millis(300);

    fn input(mode: ShortcutActivation, is_pressed: bool) -> InputEvent {
        InputEvent {
            binding_id: BINDING.to_string(),
            hotkey_string: BINDING.to_string(),
            is_pressed,
            mode,
            hold_threshold: HOLD_THRESHOLD,
            external: false,
            received_at: Instant::now(),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Hold-or-toggle: a key held past the threshold is push-to-talk — the
    /// (deferred) release stops recording.
    #[test]
    fn hold_or_toggle_long_hold_stops_on_release() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        assert!(matches!(
            state.on_input(input(mode, true), t0),
            Some(Effect::Start { .. })
        ));
        assert!(state.on_input(input(mode, false), t0 + ms(800)).is_none());
        assert!(
            matches!(state.on_grace_expired(), Some(Effect::Stop { .. })),
            "an 800ms hold must stop when its release grace elapses"
        );
        assert_eq!(state.stage, processing_stage(BINDING));
    }

    /// Hold-or-toggle: a tap keeps recording (locked on); the next press stops.
    #[test]
    fn hold_or_toggle_tap_locks_recording_until_next_press() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        assert!(matches!(
            state.on_input(input(mode, true), t0),
            Some(Effect::Start { .. })
        ));
        assert!(state.on_input(input(mode, false), t0 + ms(120)).is_none());
        assert!(
            state.on_grace_expired().is_none(),
            "a 120ms tap must not stop recording"
        );
        assert_eq!(state.stage, recording_stage(BINDING));
        assert!(state.is_locked());

        // Seconds later the user presses again to finish.
        assert!(matches!(
            state.on_input(input(mode, true), t0 + ms(5000)),
            Some(Effect::Stop { .. })
        ));
        assert_eq!(state.stage, processing_stage(BINDING));
        // The release of that stopping press lands in the busy window and is
        // ignored, so nothing is remembered for the drain.
        assert!(state.on_input(input(mode, false), t0 + ms(5080)).is_none());
        assert!(state.on_processing_finished().is_none());
        assert_eq!(state.stage, Stage::Idle);
    }

    /// Regression for #2089: the first activation after startup blocks the
    /// coordinator thread in `Effect::Start` while the microphone initializes
    /// (~400ms in the report). A short tap whose release is queued behind
    /// that block must still classify as a tap. The loop therefore measures
    /// the hold from the sender's `received_at` stamps (edge-to-edge), never
    /// from its own dequeue time; this drives the machine with exactly those
    /// stamps. Before the fix the release was stamped at dequeue — after the
    /// init — so a 150ms tap measured past the 300ms threshold, the
    /// just-started recording stopped on the spot, and the transcription
    /// came back empty.
    #[test]
    fn auto_mode_tap_survives_first_activation_start_latency() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        let mut press = input(mode, true);
        press.received_at = t0;
        assert!(matches!(
            state.on_input(press, t0),
            Some(Effect::Start { .. })
        ));

        // The user taps: the key really goes up 150ms in, while the
        // coordinator is still blocked initializing the microphone. The
        // release carries the edge time, not the much later dequeue time.
        let mut release = input(mode, false);
        release.received_at = t0 + ms(150);
        assert!(state.on_input(release, t0 + ms(150)).is_none());
        assert!(
            state.on_grace_expired().is_none(),
            "a 150ms tap measured edge-to-edge must not stop the recording"
        );
        assert_eq!(state.stage, recording_stage(BINDING));
        assert!(state.is_locked(), "the tap must lock the session on");

        // The next press — long after the drain of that empty start — is what
        // ends the session, per tap semantics.
        let mut stop_press = input(mode, true);
        stop_press.received_at = t0 + ms(5000);
        assert!(matches!(
            state.on_input(stop_press, t0 + ms(5000)),
            Some(Effect::Stop { .. })
        ));
    }

    /// Hold-or-toggle: a locked session ignores stray releases — only a press
    /// ends it.
    #[test]
    fn hold_or_toggle_locked_session_ignores_release() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        state.on_input(input(mode, true), t0);
        state.on_input(input(mode, false), t0 + ms(100));
        assert!(state.on_grace_expired().is_none());
        assert!(state.is_locked());

        assert!(state.on_input(input(mode, false), t0 + ms(900)).is_none());
        assert!(
            state.grace_deadline().is_none(),
            "no release may be deferred once locked"
        );
        assert_eq!(state.stage, recording_stage(BINDING));
    }

    /// Hold-or-toggle: while the key is genuinely held, extra presses do not
    /// stop the recording (that is the release's job).
    #[test]
    fn hold_or_toggle_press_while_held_is_ignored() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        state.on_input(input(mode, true), t0);
        assert!(state.on_input(input(mode, true), t0 + ms(400)).is_none());
        assert_eq!(state.stage, recording_stage(BINDING));
        assert!(!state.is_locked());
    }

    /// Hold-or-toggle under X11 auto-repeat: the synthesized release/press
    /// pairs must not be misread as taps. The hold is measured from the
    /// original key-down to the genuine key-up.
    #[test]
    fn hold_or_toggle_autorepeat_burst_is_one_long_hold() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        let mut clock = t0;

        assert!(matches!(
            state.on_input(input(mode, true), clock),
            Some(Effect::Start { .. })
        ));
        // ~600ms of auto-repeat pairs a few ms apart.
        for _ in 0..60 {
            clock += ms(5);
            assert!(state.on_input(input(mode, false), clock).is_none());
            clock += ms(5);
            assert!(state.on_input(input(mode, true), clock).is_none());
            assert!(
                state.grace_deadline().is_none(),
                "auto-repeat press must cancel the deferred release"
            );
        }
        assert!(!state.is_locked(), "no tap may be classified mid-burst");

        clock += ms(5);
        assert!(state.on_input(input(mode, false), clock).is_none());
        assert!(
            matches!(state.on_grace_expired(), Some(Effect::Stop { .. })),
            "the genuine release after a ~600ms hold must stop recording"
        );
    }

    /// Hold-or-toggle: a press remembered during the busy window is measured
    /// from the real key-down, so a hold that straddles the drain still counts
    /// as a hold when it is released shortly after recording actually starts.
    #[test]
    fn hold_or_toggle_remembered_press_measures_hold_from_real_key_down() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        // Previous session: hold, release, stop → Processing.
        state.on_input(input(mode, true), t0);
        state.on_input(input(mode, false), t0 + ms(800));
        assert!(matches!(
            state.on_grace_expired(),
            Some(Effect::Stop { .. })
        ));

        // Pressed again while busy; still held when the pipeline drains 700ms later.
        assert!(state.on_input(input(mode, true), t0 + ms(1000)).is_none());
        assert!(matches!(
            state.on_processing_finished(),
            Some(Effect::Start { .. })
        ));
        // Released 100ms after recording began — but 800ms after key-down.
        assert!(state.on_input(input(mode, false), t0 + ms(1800)).is_none());
        assert!(
            matches!(state.on_grace_expired(), Some(Effect::Stop { .. })),
            "held 800ms overall: must stop, not lock"
        );
    }

    /// Toggle: releases never stop, the next press does. (Toggle is the
    /// combined machine with the session locked from the start.)
    #[test]
    fn toggle_mode_ignores_release_and_stops_on_next_press() {
        let mode = ShortcutActivation::Toggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        assert!(matches!(
            state.on_input(input(mode, true), t0),
            Some(Effect::Start { .. })
        ));
        assert!(state.is_locked());
        assert!(state.on_input(input(mode, false), t0 + ms(100)).is_none());
        assert!(
            state.grace_deadline().is_none(),
            "toggle never defers releases"
        );
        assert!(state.on_input(input(mode, false), t0 + ms(3000)).is_none());
        assert!(matches!(
            state.on_input(input(mode, true), t0 + ms(4000)),
            Some(Effect::Stop { .. })
        ));
    }

    /// Push-to-talk: even a very short press stops on release — there is no
    /// tap-to-lock in this mode (hold threshold of zero).
    #[test]
    fn push_to_talk_short_press_still_stops_on_release() {
        let mode = ShortcutActivation::PushToTalk;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        assert!(matches!(
            state.on_input(input(mode, true), t0),
            Some(Effect::Start { .. })
        ));
        assert!(state.on_input(input(mode, false), t0 + ms(40)).is_none());
        assert!(matches!(
            state.on_grace_expired(),
            Some(Effect::Stop { .. })
        ));
    }

    /// Cancel (Escape) during a locked hold-or-toggle session resets cleanly so
    /// the next press starts a fresh recording rather than stopping a dead one.
    #[test]
    fn hold_or_toggle_cancel_clears_locked_session() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        state.on_input(input(mode, true), t0);
        state.on_input(input(mode, false), t0 + ms(100));
        assert!(state.on_grace_expired().is_none());
        assert!(state.is_locked());

        state.on_cancel(true);
        assert_eq!(state.stage, Stage::Idle);
        assert!(!state.is_locked());
        assert!(matches!(
            state.on_input(input(mode, true), t0 + ms(2000)),
            Some(Effect::Start { .. })
        ));
    }

    /// Switching to toggle while an unlocked hold recording is running must not
    /// strand it: in toggle mode a press always stops.
    #[test]
    fn toggle_press_stops_recording_started_as_hold() {
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();

        state.on_input(input(ShortcutActivation::HoldOrToggle, true), t0);
        assert!(!state.is_locked());
        assert!(matches!(
            state.on_input(input(ShortcutActivation::Toggle, true), t0 + ms(2000)),
            Some(Effect::Stop { .. })
        ));
    }

    // Hold-vs-tap classification while the previous transcription is busy.
    fn hold_or_toggle_into_processing(state: &mut CoordinatorState, t0: Instant) {
        let mode = ShortcutActivation::HoldOrToggle;
        assert!(matches!(
            state.on_input(input(mode, true), t0),
            Some(Effect::Start { .. })
        ));
        assert!(state.on_input(input(mode, false), t0 + ms(800)).is_none());
        assert!(matches!(
            state.on_grace_expired(),
            Some(Effect::Stop { .. })
        ));
        assert_eq!(state.stage, processing_stage(BINDING));
    }

    #[test]
    fn hold_or_toggle_tap_during_processing_queues_locked_start() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        hold_or_toggle_into_processing(&mut state, t0);

        assert!(state.on_input(input(mode, true), t0 + ms(1000)).is_none());
        assert!(state.on_input(input(mode, false), t0 + ms(1100)).is_none());
        assert!(state.on_grace_expired().is_none());
        assert!(state.is_locked(), "a busy tap should queue a locked start");
        assert!(matches!(
            state.on_processing_finished(),
            Some(Effect::Start { .. })
        ));
        assert!(state.is_locked());
    }

    #[test]
    fn hold_or_toggle_completed_hold_during_processing_nets_noop() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        hold_or_toggle_into_processing(&mut state, t0);

        assert!(state.on_input(input(mode, true), t0 + ms(1000)).is_none());
        assert!(state.on_input(input(mode, false), t0 + ms(1600)).is_none());
        assert!(state.on_grace_expired().is_none());
        assert!(!state.is_locked());

        assert!(
            state.on_processing_finished().is_none(),
            "a 600ms hold that ended before the drain has nothing left to start"
        );
        assert_eq!(state.stage, Stage::Idle);
    }

    #[test]
    fn hold_or_toggle_two_taps_during_processing_net_noop() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        hold_or_toggle_into_processing(&mut state, t0);

        assert!(state.on_input(input(mode, true), t0 + ms(1000)).is_none());
        assert!(state.on_input(input(mode, false), t0 + ms(1100)).is_none());
        assert!(state.on_grace_expired().is_none());
        assert!(state.is_locked());

        assert!(state.on_input(input(mode, true), t0 + ms(1500)).is_none());
        assert!(
            !state.is_locked(),
            "the second tap's press forgets the queued tap"
        );
        assert!(state.on_input(input(mode, false), t0 + ms(1600)).is_none());
        assert!(state.grace_deadline().is_none());

        assert!(state.on_processing_finished().is_none());
        assert_eq!(state.stage, Stage::Idle);
    }

    #[test]
    fn ptt_tap_inside_busy_window_nets_noop() {
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        hold_or_toggle_into_processing(&mut state, t0);

        assert!(state.on_input(ptt_input(true), t0 + ms(1000)).is_none());
        assert!(state.on_input(ptt_input(false), t0 + ms(1040)).is_none());
        assert!(state.on_grace_expired().is_none());
        assert!(state.on_processing_finished().is_none());
    }

    /// The pipeline drains inside the 50ms grace of a busy tap: recording
    /// starts first (unlocked, from the real key-down), and the grace then
    /// resolves against the live recording, locking it as the tap it was.
    #[test]
    fn hold_or_toggle_drain_inside_busy_release_grace_still_classifies_tap() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        hold_or_toggle_into_processing(&mut state, t0);

        assert!(state.on_input(input(mode, true), t0 + ms(1000)).is_none());
        assert!(state.on_input(input(mode, false), t0 + ms(1100)).is_none());
        assert!(matches!(
            state.on_processing_finished(),
            Some(Effect::Start { .. })
        ));
        assert!(!state.is_locked());

        assert!(state.on_grace_expired().is_none());
        assert!(state.is_locked(), "the deferred 100ms release is a tap");
    }

    /// X11 auto-repeat while busy, key still held at the drain: recording
    /// starts measured from the first press, not from the last synthesized
    /// press before the drain. Released 400ms after the real key-down but
    /// only ~100ms after the drain — a hold, so it must stop rather than lock.
    #[test]
    fn hold_or_toggle_autorepeat_burst_straddling_drain_measures_from_first_press() {
        let mode = ShortcutActivation::HoldOrToggle;
        let mut state = CoordinatorState::new();
        let t0 = Instant::now();
        hold_or_toggle_into_processing(&mut state, t0);

        let mut clock = t0 + ms(1000);
        assert!(state.on_input(input(mode, true), clock).is_none());
        for _ in 0..30 {
            clock += ms(5);
            assert!(state.on_input(input(mode, false), clock).is_none());
            clock += ms(5);
            assert!(state.on_input(input(mode, true), clock).is_none());
            assert!(state.grace_deadline().is_none());
        }

        // Drain at ~t0 + 1300ms with the key still down.
        assert!(matches!(
            state.on_processing_finished(),
            Some(Effect::Start { .. })
        ));
        assert!(!state.is_locked());

        for _ in 0..10 {
            clock += ms(5);
            assert!(state.on_input(input(mode, false), clock).is_none());
            clock += ms(5);
            assert!(state.on_input(input(mode, true), clock).is_none());
        }
        assert_eq!(clock, t0 + ms(1400));
        assert!(state.on_input(input(mode, false), clock).is_none());
        assert!(
            matches!(state.on_grace_expired(), Some(Effect::Stop { .. })),
            "held 400ms since the real key-down: must stop, not lock"
        );
        assert_eq!(state.stage, processing_stage(BINDING));
    }

    /// 2026-10-06: a cold start blocked the coordinator thread for 416ms, so
    /// a 100ms tap's release was only dequeued ~400ms after the press. Timed
    /// from the dequeue it read as a hold and stopped a 0-sample recording.
    #[test]
    fn a_tap_stays_a_tap_when_its_release_is_dequeued_late() {
        let mut state = CoordinatorState::new();
        let pressed = Instant::now();
        let mut press = input(ShortcutActivation::HoldOrToggle, true);
        press.received_at = pressed;
        assert!(matches!(
            dispatch_input(&mut state, press),
            Some(Effect::Start { .. })
        ));

        let mut release = input(ShortcutActivation::HoldOrToggle, false);
        release.received_at = pressed + ms(100);
        // The coordinator reaches the release only after a slow start effect.
        std::thread::sleep(ms(400));
        assert!(dispatch_input(&mut state, release).is_none());

        assert!(
            state.on_grace_expired().is_none(),
            "a 100ms tap must lock the session on, not stop it"
        );
        assert!(state.is_locked());
    }
}
