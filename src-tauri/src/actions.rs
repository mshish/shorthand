#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::apple_intelligence;
use crate::audio_feedback::{play_feedback_sound, play_feedback_sound_blocking, SoundType};
use crate::audio_toolkit::VadPolicy;
use crate::follow_stream::{Speaker, StartFailureCode};
use crate::managers::audio::{recording_notice_code, AudioRecordingManager};
use crate::managers::history::HistoryManager;
use crate::managers::model::ModelManager;
use crate::managers::transcription::policy::{live_decode, LiveDecode, ModelTraits};
use crate::managers::transcription::{
    cancel_active_streams, transcription_managers, ActiveStreamManagers, StreamTranscriptMerger,
    StreamWorkKind, Transcription, TranscriptionManager,
};
use crate::notices::{self, Notice, NoticeCode, NoticeLevel, NoticeSource};
use crate::settings::{get_settings, AppSettings, OverlayStyle, APPLE_INTELLIGENCE_PROVIDER_ID};
use crate::shortcut;
use crate::tray::{set_tray_state, TrayIconState};
use crate::tray_i18n::get_app_transcript_translations;
use crate::utils::{
    self, show_processing_overlay, show_recording_overlay, show_transcribing_overlay,
};
use crate::TranscriptionCoordinator;
use log::{debug, error, warn};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

/// How a dictation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptionOutcome {
    /// The text was typed.
    Typed,
    /// Nothing was heard, so nothing was typed.
    Empty,
    /// The microphone sent only digital silence (e.g. muted).
    Silent,
    /// Transcribing or pasting failed.
    Failed,
}

/// Emitted when a dictation finishes (not on cancel); onboarding uses it to measure speed.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct TranscriptionCompleteEvent {
    pub outcome: TranscriptionOutcome,
    pub audio_seconds: f64,
    pub wait_seconds: f64,
}

fn emit_transcription_complete(
    app: &AppHandle,
    outcome: TranscriptionOutcome,
    sample_count: usize,
    stop_time: Instant,
) {
    let event = TranscriptionCompleteEvent {
        outcome,
        audio_seconds: sample_count as f64
            / crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE as f64,
        wait_seconds: stop_time.elapsed().as_secs_f64(),
    };
    if let Err(e) = event.emit(app) {
        warn!("Failed to emit transcription complete: {e}");
    }
}

/// Nothing on either lane. A Meeting where only the others spoke, or one with
/// a muted microphone, still has a transcript.
fn nothing_captured(mic_samples: usize, system_samples: usize) -> bool {
    mic_samples == 0 && system_samples == 0
}

/// Nothing to type: `Silent` if the microphone sent only zeros, else `Empty`.
fn empty_outcome(input_silent: bool) -> TranscriptionOutcome {
    if input_silent {
        TranscriptionOutcome::Silent
    } else {
        TranscriptionOutcome::Empty
    }
}

/// Ends a dictation that has nothing to type. A microphone that sent only
/// digital silence (muted, or the wrong default device) gets a notice, so it
/// doesn't look like the model missed the speech (#1899).
fn finish_without_text(
    app: &AppHandle,
    input_silent: bool,
    sample_count: usize,
    stop_time: Instant,
) {
    if input_silent {
        warn!("The microphone sent only digital silence; nothing was transcribed");
        notices::raise(
            app,
            Notice::new(NoticeCode::MicrophoneSilent, NoticeSource::Dictation),
        );
    } else {
        utils::hide_recording_overlay(app);
    }
    set_tray_state(app, TrayIconState::Idle);
    emit_transcription_complete(app, empty_outcome(input_silent), sample_count, stop_time);
}

const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Deadline for the whole post-processing step, retries included. The HTTP
/// client only bounds connecting, so an endpoint that accepts the request and
/// never answers would otherwise hold the dictation until a proxy gives up.
const POST_PROCESS_TIMEOUT: Duration = Duration::from_secs(60);

/// Bumped per recording session, so a late paste from an earlier session
/// doesn't reset the tray or hide the overlay of a newer one.
static RECORDING_SESSION: AtomicU64 = AtomicU64::new(0);

/// The fixed `error_type` code for a recording that couldn't start, shared by
/// the `--follow-stream` `start_failed` code, the overlay error and telemetry.
/// Derived from upstream's notice classification so the two cannot disagree.
fn recording_error_type(error: &anyhow::Error) -> &'static str {
    crate::shorthand::overlay_error::start_failure_error_type(recording_notice_code(error))
}

/// Classifies the errors `try_start_recording` can return for
/// `--follow-stream`, from the recorder's own error kind. The two typed
/// distinctions are the same ones the UI recognizes; every other
/// recorder/VAD/device-open failure is one honest catch-all.
fn start_failure_code(error: &anyhow::Error) -> StartFailureCode {
    match recording_error_type(error) {
        "microphone_permission_denied" => StartFailureCode::MicrophonePermissionDenied,
        "no_input_device" => StartFailureCode::NoInputDevice,
        _ => StartFailureCode::AudioCaptureFailed,
    }
}

/// Drop guard that notifies the [`TranscriptionCoordinator`] when the
/// transcription pipeline finishes — whether it completes normally or panics —
/// including immediate model unloading on early exits.
struct FinishGuard(AppHandle, Arc<TranscriptionManager>);
impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.1.maybe_unload_immediately("transcription session");
        if let Some(c) = self.0.try_state::<TranscriptionCoordinator>() {
            c.notify_processing_finished();
        }
        // The pipeline just freed its large transient buffers (captured PCM,
        // WAV copy, engine scratch); hand the cached pages back to the OS so
        // they don't sit in malloc arenas until they get swapped out (#1792).
        crate::memory::trim_freed_memory();
    }
}

/// Publishes a terminal follow-stream event if the transcription pipeline ended
/// without one — a panic, or any future early return that forgets its terminal.
/// A no-op on every normal path, because the real terminal already cleared the
/// hub's active session (or, once superseded, `FollowStreamHub::finish_with`
/// drops this call as stale on its own).
///
/// Carries the session id captured when this guard was constructed — the
/// same id `TranscribeAction::stop`'s `publication_session` parameter gave
/// every other terminal call in this task — rather than re-reading it from
/// anywhere else at drop time, which could by then describe a capture this
/// guard knows nothing about.
struct FollowStreamSessionGuard(AppHandle, Option<u64>);
impl Drop for FollowStreamSessionGuard {
    fn drop(&mut self) {
        if let (Some(hub), Some(session)) = (crate::follow_stream::hub(&self.0), self.1) {
            hub.error(session, "transcription ended unexpectedly");
        }
    }
}

// Shortcut Action Trait
//
// `start`'s return value and `stop`'s `publication_session` parameter carry
// the follow-stream session id `hub.begin()` allocated for this capture (or
// `None`, when the mode's own publication setting kept `start` from ever
// calling `begin`). `TranscriptionCoordinator` stores whatever `start`
// returns on `Stage::Recording`/`Stage::Processing` and hands it back to
// `stop` explicitly from there — see `Stage`'s own doc comment in
// transcription_coordinator.rs for the race this replaces: a process-wide
// cell that a newer capture could overwrite before the older one's `stop`
// ever read it.
//
// `start`'s `publication_enabled` parameter is the same idea applied to the
// *decision* that governs whether `start` calls `hub.begin()` at all, not
// just the id that decision produces. It is `Some(v)` only for an explicit
// `--start-assisted-notes` capture, whose `v` is the value
// `transcription_coordinator.rs`'s `decide_explicit_capture` already
// resolved (via `apply_mode`) to decide whether to forward the command in
// the first place — see `Effect::Start`'s doc comment there for the
// unobservable-start bug that came from `TranscribeAction::start` re-reading
// this setting a second time, later, instead of being handed the first
// read. It is `None` for the hotkey/PTT path, which has no earlier decision
// to hand down and resolves the setting itself, same as before this
// parameter existed.
pub trait ShortcutAction: Send + Sync {
    fn start(
        &self,
        app: &AppHandle,
        binding_id: &str,
        shortcut_str: &str,
        publication_enabled: Option<bool>,
    ) -> Option<u64>;
    fn stop(
        &self,
        app: &AppHandle,
        binding_id: &str,
        shortcut_str: &str,
        publication_session: Option<u64>,
    );
}

// Transcribe Action
struct TranscribeAction {
    post_process: bool,
}

/// Field name for structured output JSON schema
const TRANSCRIPTION_FIELD: &str = "transcription";

/// Strip invisible Unicode characters that some LLMs may insert
fn strip_invisible_chars(s: &str) -> String {
    s.replace(['\u{200B}', '\u{200C}', '\u{200D}', '\u{FEFF}'], "")
}

/// Strip a leading `<think>...</think>` block. Some endpoints can't disable
/// reasoning, and some local servers put the reasoning text into `content`
/// instead of a separate field — without this the user would get the model's
/// chain of thought pasted along with the cleaned transcription.
fn strip_think_block(s: &str) -> &str {
    if let Some(rest) = s.trim_start().strip_prefix("<think>") {
        if let Some(end) = rest.find("</think>") {
            return rest[end + "</think>".len()..].trim_start();
        }
    }
    s
}

/// Build a system prompt from the user's prompt template.
/// Removes `${output}` placeholder since the transcription is sent as the user message.
fn build_system_prompt(prompt_template: &str) -> String {
    prompt_template.replace("${output}", "").trim().to_string()
}

/// Returns `true` when a transcription has no meaningful content to
/// post-process (empty or whitespace-only). Used to skip the post-processing
/// LLM call when nothing was actually transcribed, which would otherwise make
/// the model reply with an error message such as "you need to provide the
/// transcription".
fn is_blank_transcription(transcription: &str) -> bool {
    transcription.trim().is_empty()
}

fn non_blank_post_processed_text(text: String) -> Option<String> {
    if is_blank_transcription(&text) {
        warn!(
            "Post-processing returned an empty response. Falling back to original transcription."
        );
        None
    } else {
        Some(text)
    }
}

async fn complete_unless_cancelled<F, C>(operation: F, is_cancelled: C) -> Option<F::Output>
where
    F: Future,
    C: Fn() -> bool,
{
    tokio::pin!(operation);

    loop {
        if is_cancelled() {
            return None;
        }

        if let Ok(result) =
            tokio::time::timeout(CANCELLATION_POLL_INTERVAL, operation.as_mut()).await
        {
            return Some(result);
        }
    }
}

fn should_use_streaming_overlay(style: OverlayStyle, is_streaming: bool) -> bool {
    style == OverlayStyle::Live && is_streaming
}

/// Decides what the post-processed transcript and its prompt should look
/// like in a history row, given the `save_transcripts` setting.
///
/// `post_processed_text` is itself a transcript — in the post-processing
/// case it is the text that actually gets pasted — so it must be gated by
/// `save_transcripts` exactly like the raw transcript is, or the setting
/// leaks the transcript into `history.db` through a side door. The prompt
/// that produced it is gated alongside it: it's the user's own template
/// rather than their speech, but a saved prompt on a row with no saved text
/// would be a dangling half-guarantee.
fn gated_post_processed_fields(
    save_transcripts: bool,
    post_processed_text: Option<String>,
    post_process_prompt: Option<String>,
) -> (Option<String>, Option<String>) {
    if save_transcripts {
        (post_processed_text, post_process_prompt)
    } else {
        (None, None)
    }
}

fn combine_finalize_results<M, S>(
    mic: anyhow::Result<M>,
    system: anyhow::Result<Option<S>>,
) -> (anyhow::Result<M>, Option<S>) {
    let system = match system {
        Ok(result) => result,
        Err(err) => {
            error!("System-audio stream finalize failed; continuing with microphone: {err}");
            None
        }
    };
    (mic, system)
}

/// What became of a transcription's post-processing.
#[derive(Debug, PartialEq, Eq)]
enum PostProcessOutcome {
    /// There was no speech to process.
    Skipped,
    Done(String),
    /// The user asked for it, but it couldn't run or produced nothing, so the
    /// transcript goes out as it is.
    Failed,
}

/// Fork-only: the API key lives in the OS credential store, not in settings, so
/// this reads it there and hands the rest to [`post_process_with_key`].
async fn post_process_transcription(
    app: &AppHandle,
    settings: &AppSettings,
    transcription: &str,
) -> PostProcessOutcome {
    post_process_with_key(settings, transcription, |provider_id| {
        let slot = crate::shorthand::credentials::CredentialSlot::PostProcess {
            provider_id: provider_id.to_string(),
        };
        app.state::<Arc<crate::shorthand::credentials::CredentialStore>>()
            .get(&slot)
            .map(Option::unwrap_or_default)
            .map_err(|error| error.to_string())
    })
    .await
}

async fn post_process_with_key(
    settings: &AppSettings,
    transcription: &str,
    api_key_for: impl FnOnce(&str) -> Result<String, String>,
) -> PostProcessOutcome {
    if is_blank_transcription(transcription) {
        debug!("Post-processing skipped because the transcription is empty");
        return PostProcessOutcome::Skipped;
    }

    let provider = match settings.active_post_process_provider().cloned() {
        Some(provider) => provider,
        None => {
            warn!("Post-processing enabled but no provider is selected");
            return PostProcessOutcome::Failed;
        }
    };

    let model = settings
        .post_process_models
        .get(&provider.id)
        .cloned()
        .unwrap_or_default();

    if model.trim().is_empty() {
        warn!(
            "Post-processing skipped because provider '{}' has no model configured",
            provider.id
        );
        return PostProcessOutcome::Failed;
    }

    let selected_prompt_id = match &settings.post_process_selected_prompt_id {
        Some(id) => id.clone(),
        None => {
            warn!("Post-processing skipped because no prompt is selected");
            return PostProcessOutcome::Failed;
        }
    };

    let prompt = match settings
        .post_process_prompts
        .iter()
        .find(|prompt| prompt.id == selected_prompt_id)
    {
        Some(prompt) => prompt.prompt.clone(),
        None => {
            warn!(
                "Post-processing skipped because prompt '{}' was not found",
                selected_prompt_id
            );
            return PostProcessOutcome::Failed;
        }
    };

    if prompt.trim().is_empty() {
        warn!("Post-processing skipped because the selected prompt is empty");
        return PostProcessOutcome::Failed;
    }

    debug!(
        "Starting LLM post-processing with provider '{}' (model: {})",
        provider.id, model
    );

    let api_key = match api_key_for(&provider.id) {
        Ok(api_key) => api_key,
        Err(error) => {
            // The message is the platform's own; it never holds the key.
            warn!(
                "Post-processing skipped because provider '{}' key could not be read: {error}",
                provider.id
            );
            return PostProcessOutcome::Failed;
        }
    };

    // Ask these providers to skip reasoning/thinking — post-processing rarely
    // benefits from it and it adds seconds of latency. llm_client picks the
    // field the endpoint understands and retries without it if rejected.
    let disable_reasoning = matches!(provider.id.as_str(), "custom" | "openrouter");

    if provider.supports_structured_output {
        debug!("Using structured outputs for provider '{}'", provider.id);

        let system_prompt = build_system_prompt(&prompt);
        let user_content = transcription.to_string();

        // Handle Apple Intelligence separately since it uses native Swift APIs
        if provider.id == APPLE_INTELLIGENCE_PROVIDER_ID {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                if !apple_intelligence::check_apple_intelligence_availability() {
                    debug!(
                        "Apple Intelligence selected but not currently available on this device"
                    );
                    return PostProcessOutcome::Failed;
                }

                let token_limit = model.trim().parse::<i32>().unwrap_or(0);
                return match apple_intelligence::process_text_with_system_prompt(
                    &system_prompt,
                    &user_content,
                    token_limit,
                ) {
                    Ok(result) => {
                        if result.trim().is_empty() {
                            debug!("Apple Intelligence returned an empty response");
                            PostProcessOutcome::Failed
                        } else {
                            let result = strip_invisible_chars(&result);
                            debug!(
                                "Apple Intelligence post-processing succeeded. Output length: {} chars",
                                result.len()
                            );
                            PostProcessOutcome::Done(result)
                        }
                    }
                    Err(err) => {
                        error!("Apple Intelligence post-processing failed: {}", err);
                        PostProcessOutcome::Failed
                    }
                };
            }

            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            {
                debug!("Apple Intelligence provider selected on unsupported platform");
                return PostProcessOutcome::Failed;
            }
        }

        // Define JSON schema for transcription output
        let json_schema = serde_json::json!({
            "type": "object",
            "properties": {
                (TRANSCRIPTION_FIELD): {
                    "type": "string",
                    "description": "The cleaned and processed transcription text"
                }
            },
            "required": [TRANSCRIPTION_FIELD],
            "additionalProperties": false
        });

        match crate::llm_client::send_chat_completion_with_schema(
            &provider,
            api_key.clone(),
            &model,
            user_content,
            Some(system_prompt),
            Some(json_schema),
            disable_reasoning,
        )
        .await
        {
            Ok(Some(content)) => {
                // Parse the JSON response to extract the transcription field
                let content = strip_think_block(&content);
                match serde_json::from_str::<serde_json::Value>(content) {
                    Ok(json) => {
                        if let Some(transcription_value) =
                            json.get(TRANSCRIPTION_FIELD).and_then(|t| t.as_str())
                        {
                            let result = strip_invisible_chars(transcription_value);
                            debug!(
                                "Structured output post-processing succeeded for provider '{}'. Output length: {} chars",
                                provider.id,
                                result.len()
                            );
                            return PostProcessOutcome::Done(result);
                        } else {
                            error!("Structured output response missing 'transcription' field");
                            return PostProcessOutcome::Done(strip_invisible_chars(content));
                        }
                    }
                    Err(e) => {
                        error!(
                            "Failed to parse structured output JSON: {}. Returning raw content.",
                            e
                        );
                        return PostProcessOutcome::Done(strip_invisible_chars(content));
                    }
                }
            }
            Ok(None) => {
                error!("LLM API response has no content");
                return PostProcessOutcome::Failed;
            }
            Err(e) => {
                warn!(
                    "Structured output failed for provider '{}': {}. Falling back to legacy mode.",
                    provider.id, e
                );
                // Fall through to legacy mode below
            }
        }
    }

    // Legacy mode: Replace ${output} variable in the prompt with the actual text
    let processed_prompt = prompt.replace("${output}", transcription);
    debug!("Processed prompt length: {} chars", processed_prompt.len());

    match crate::llm_client::send_chat_completion(
        &provider,
        api_key,
        &model,
        processed_prompt,
        disable_reasoning,
    )
    .await
    {
        Ok(Some(content)) => {
            let content = strip_invisible_chars(strip_think_block(&content));
            debug!(
                "LLM post-processing succeeded for provider '{}'. Output length: {} chars",
                provider.id,
                content.len()
            );
            PostProcessOutcome::Done(content)
        }
        Ok(None) => {
            error!("LLM API response has no content");
            PostProcessOutcome::Failed
        }
        Err(e) => {
            error!(
                "LLM post-processing failed for provider '{}': {}. Falling back to original transcription.",
                provider.id,
                e
            );
            PostProcessOutcome::Failed
        }
    }
}

pub(crate) struct ProcessedTranscription {
    pub final_text: String,
    pub post_processed_text: Option<String>,
    pub post_process_prompt: Option<String>,
    /// `final_text` is the bare transcript because post-processing failed.
    pub post_process_failed: bool,
}

pub(crate) async fn process_transcription_output(
    app: &AppHandle,
    transcription: &str,
    post_process: bool,
) -> ProcessedTranscription {
    let settings = crate::shorthand::dictation::resolve_settings(app);
    let mut final_text = transcription.to_string();
    let mut post_processed_text: Option<String> = None;
    let mut post_process_prompt: Option<String> = None;
    let mut post_process_failed = false;

    if post_process {
        // A reply that's blank once cleaned is no better than none.
        let outcome = match tokio::time::timeout(
            POST_PROCESS_TIMEOUT,
            post_process_transcription(app, &settings, &final_text),
        )
        .await
        {
            Ok(PostProcessOutcome::Done(text)) => non_blank_post_processed_text(text)
                .map_or(PostProcessOutcome::Failed, PostProcessOutcome::Done),
            Ok(outcome) => outcome,
            Err(_) => {
                warn!(
                    "Post-processing timed out after {:?}; pasting the original transcription",
                    POST_PROCESS_TIMEOUT
                );
                PostProcessOutcome::Failed
            }
        };
        match outcome {
            PostProcessOutcome::Skipped => {}
            PostProcessOutcome::Failed => post_process_failed = true,
            PostProcessOutcome::Done(processed_text) => {
                post_processed_text = Some(processed_text.clone());
                final_text = processed_text;

                if let Some(prompt_id) = &settings.post_process_selected_prompt_id {
                    if let Some(prompt) = settings
                        .post_process_prompts
                        .iter()
                        .find(|prompt| &prompt.id == prompt_id)
                    {
                        post_process_prompt = Some(prompt.prompt.clone());
                    }
                }
            }
        }
    }

    ProcessedTranscription {
        final_text,
        post_processed_text,
        post_process_prompt,
        post_process_failed,
    }
}

impl ShortcutAction for TranscribeAction {
    fn start(
        &self,
        app: &AppHandle,
        binding_id: &str,
        _shortcut_str: &str,
        publication_enabled: Option<bool>,
    ) -> Option<u64> {
        let start_time = Instant::now();
        debug!("TranscribeAction::start called for binding: {}", binding_id);
        crate::shorthand::mode::set_active(app, binding_id);
        crate::shorthand::telemetry::capture_started();

        // An always-on microphone can still be open from the previous mode.
        // Align its shared loopback lane before either stream managers are
        // selected or microphone capture is allowed to start. Otherwise a
        // Meeting's system stream could leak into a Dictation action that has
        // explicitly disabled system audio.
        let rm = app.state::<Arc<AudioRecordingManager>>();
        // A broken system-audio lane must never break dictation. This fails
        // whenever the recorder is not Idle -- a push-to-talk retrigger, or a
        // hotkey pressed while the previous capture is still Stopping -- and
        // returning here would leave the user with an error toast and no
        // dictation at all. Microphone capture is unaffected either way, so
        // log and carry on into a microphone-only session.
        if let Err(error) = rm.prepare_system_audio_for_active_mode() {
            warn!("Failed to configure system audio for active mode, continuing microphone-only: {error}");
        }

        // Load ASR model and VAD model in parallel
        let kickoff_started = Instant::now();
        let tm = Arc::clone(&app.state::<Arc<TranscriptionManager>>());
        // An empty selection has nothing to load; the check below says so.
        let selected_model = get_settings(app).selected_model;
        let load_started = !selected_model.is_empty() && tm.initiate_model_load(true);
        if !selected_model.is_empty() {
            for manager in transcription_managers(app) {
                if !Arc::ptr_eq(&manager, &tm) {
                    manager.initiate_model_load(false);
                }
            }
        }
        let rm_clone = Arc::clone(&rm);
        std::thread::spawn(move || {
            if let Err(e) = rm_clone.preload_vad() {
                debug!("VAD pre-load failed: {}", e);
            }
        });
        let kickoff_elapsed = kickoff_started.elapsed();

        // Don't open the mic if nothing can transcribe the recording. A load
        // started above reports its own failure; one already running doesn't.
        // This is not an early return:
        // a capture accepted over `--follow-stream` must still end in
        // `start_failed` (FOLLOW_STREAM.md, "Explicit start/stop commands"),
        // so the reason goes through the same failure path as a mic that
        // won't open, below.
        let mut no_model_error: Option<String> = None;
        if !tm.is_model_loaded() {
            if selected_model.is_empty() {
                warn!("Not starting recording: no model is selected");
                tm.raise_no_model_selected();
                no_model_error = Some("No model is selected".to_string());
            } else if let Err(e) = app
                .state::<Arc<ModelManager>>()
                .get_model_path(&selected_model)
            {
                warn!("Not starting recording: no model can transcribe it ({})", e);
                no_model_error = Some(format!("No model can transcribe the recording: {e}"));
                if !load_started {
                    tm.raise_model_load_failed(&selected_model, &e);
                }
            }
        }

        let binding_id = binding_id.to_string();
        RECORDING_SESSION.fetch_add(1, Ordering::SeqCst);
        let tray_started = Instant::now();
        set_tray_state(app, TrayIconState::Recording);
        let tray_elapsed = tray_started.elapsed();

        // Get the microphone mode to determine audio feedback timing
        let plan_started = Instant::now();
        let settings = get_settings(app);
        let is_always_on = settings.always_on_microphone;

        let selected_model_info = app
            .state::<Arc<ModelManager>>()
            .get_model_info(&settings.selected_model);

        // Use the app-facing model capability as the single pre-recording source
        // for live streaming decisions. Unknown support is represented as false
        // until the model registry is updated by discovery or runtime load.
        let model_supports_streaming = selected_model_info
            .as_ref()
            .map(|m| m.supports_streaming)
            .unwrap_or(false);
        let vad_policy = if !settings.vad_enabled {
            VadPolicy::Disabled
        } else if model_supports_streaming {
            VadPolicy::Streaming
        } else {
            VadPolicy::Offline
        };
        // Before the model loads, whether it keeps its accuracy on long audio
        // is unknown, so assume not: the worker decides again with the loaded
        // model, and a wrong guess costs only an idle worker.
        let expected_model = ModelTraits {
            streaming: model_supports_streaming,
            long_form: false,
        };
        let live = live_decode(expected_model, settings.long_form_chunking) != LiveDecode::None;
        let managers = if live {
            transcription_managers(app)
        } else {
            Vec::new()
        };
        crate::overlay::set_dual_lane_overlay(managers.len() > 1);
        if live {
            if let Some(merger) = app.try_state::<StreamTranscriptMerger>() {
                merger.begin_session(managers.len() > 1);
            }
            app.state::<ActiveStreamManagers>()
                .capture(managers.clone());
            // Each manager guards its own worker. The optional system lane is
            // independently started and can refuse/fail without affecting mic.
            for manager in managers {
                manager.start_stream();
            }
        }
        let plan_elapsed = plan_started.elapsed();

        // Sizing the overlay follows the same advertised capability. A model that
        // doesn't stream (or whose capability is not known yet) gets the compact
        // pill instead of an oversized transparent live window.
        let overlay_started = Instant::now();
        match crate::shorthand::dictation::resolve_settings(app).overlay_style {
            OverlayStyle::Live if model_supports_streaming => utils::show_streaming_overlay(app),
            OverlayStyle::Live | OverlayStyle::Minimal => show_recording_overlay(app),
            // show_overlay_state no-ops on None and never runs, so this arm
            // must update the capture-events cache itself.
            OverlayStyle::None => utils::set_capture_overlay_events_enabled(false),
        }
        // Everything above runs before capture can begin, so each span here is
        // added keypress->capture latency.
        debug!(
            "start-path pre-recording steps: model_kickoff={:?} tray={:?} settings+stream_plan={:?} overlay={:?}",
            kickoff_elapsed,
            tray_elapsed,
            plan_elapsed,
            overlay_started.elapsed()
        );
        debug!("Microphone mode - always_on: {}", is_always_on);

        let mut recording_error: Option<anyhow::Error> = None;
        // Becomes this call's return value. The coordinator carries whatever
        // ends up here onto `Stage::Recording` (see
        // `CoordinatorState::on_start_result`) and passes it explicitly into
        // `stop`'s `publication_session` parameter when this capture ends —
        // never a process-wide cell read at some later point, which is what
        // previously let a *newer* capture's id silently replace an older
        // one still finishing (see `Stage`'s doc comment in
        // transcription_coordinator.rs).
        let mut follow_stream_session: Option<u64> = None;
        // `run_effect` in transcription_coordinator.rs resolves this via
        // `apply_mode` for both the explicit and hotkey/PTT start paths (see
        // `Effect::Start`'s doc comment) and always calls `action.start` with
        // `Some(...)`. The only other caller of `action.start`
        // (`shortcut/handler.rs`) does pass `None`, but only ever for the
        // "cancel" and "test" bindings, which route to
        // `CancelAction`/`TestAction` -- both ignore this parameter entirely
        // (see `ShortcutAction::start`'s doc comment). So `None` never
        // reaches `TranscribeAction::start` today.
        //
        // The fallback resolves it here instead, and is sound *at this call
        // site specifically*: `mode::set_active` is the first thing this
        // method does, far above, so `resolve_settings` reads the mode of the
        // capture now starting rather than the previous one. That is not true
        // of the coordinator, which decides before any `set_active` has run
        // for the capture in question -- which is why `decide_explicit_capture`
        // uses `apply_mode(settings, requested_mode)` and must never be
        // "simplified" to this call. Do not copy this line there.
        //
        // Deliberately not an `expect()`: this branch is unreachable today,
        // but `TranscribeAction::start` runs on the coordinator thread inside
        // `run_effect`, and a panic there unwinds out of the loop's
        // `catch_unwind` and takes the whole capture lifecycle with it --
        // including, since that exit path ends any live publication, the
        // user's in-flight recording. Failing loudly is the right instinct
        // for an invariant, but not when "loudly" costs every future capture
        // until the app restarts and the correct value was available here all
        // along.
        let publication_enabled = publication_enabled.unwrap_or_else(|| {
            crate::shorthand::dictation::resolve_settings(app).follow_stream_enabled
        });
        let recording_start_time = Instant::now();
        // Fork-only: the missing model is already reported as `model_load`;
        // it must not also be counted as a microphone failure below.
        let model_missing = no_model_error.is_some();
        let start_result = match no_model_error {
            Some(e) => Err(anyhow::anyhow!(e)),
            None => rm.try_start_recording(&binding_id, vad_policy),
        };
        match start_result {
            Ok(readiness) => {
                debug!(
                    "Recording request accepted in {:?}; waiting for first microphone samples",
                    recording_start_time.elapsed()
                );
                // `begin` now means "started": emitted only once
                // `try_start_recording` has actually succeeded, so a follower
                // that sees it has real proof the microphone opened — unlike
                // before, when `begin` ran ahead of this call and could be
                // followed by a failure it never announced. Which captures
                // reach the hub at all is still the *resolved*
                // `follow_stream_enabled` value, not the mode: that is the
                // switch the Modes pane shows per mode, and gating on
                // anything else makes the UI describe a capture it is not
                // governing. Meeting ships true, dictation false, assisted
                // notes true. Skipping `begin` alone is sufficient: every
                // terminal hub call and `partial` check for an active session
                // first and silently no-op without one (pinned in
                // follow_stream::hub::tests).
                //
                // The coordinator resolves `publication_enabled` before this
                // start for both explicit and hotkey/PTT paths, then mirrors
                // that same value into `capture_state`. Using it verbatim here
                // is the invariant: another settings read anywhere in this
                // pre-recording prefix could let the snapshot say
                // `publishing:true` while `hub.begin` silently chose false (or
                // the reverse). Explicit starts also rely on the same read
                // having already passed `capture_command::decide`; a later read
                // that skipped `begin` would create a real capture with no
                // observable success, the exact race the explicit command and
                // capture-state record exist to remove.
                follow_stream_session = if publication_enabled {
                    crate::follow_stream::hub(app).and_then(|hub| {
                        hub.begin(
                            model_supports_streaming,
                            crate::shorthand::mode::active(app).into(),
                        )
                    })
                } else {
                    None
                };
                crate::shorthand::google::runner::on_capture_begin(
                    app,
                    follow_stream_session,
                    publication_enabled,
                );
                crate::shorthand::notecraft::on_capture_begin(
                    app,
                    follow_stream_session,
                    publication_enabled,
                );
                let generation = readiness.generation();
                let app_clone = app.clone();
                let rm_clone = Arc::clone(&rm);
                std::thread::spawn(move || {
                    if !readiness.wait() {
                        debug!("Microphone readiness wait ended without receiving samples");
                        return;
                    }

                    // Development-only preview hook for evaluating the brief
                    // arming animation on hardware that normally starts too fast
                    // to make it visible.
                    #[cfg(debug_assertions)]
                    if let Ok(delay_ms) = std::env::var("HANDY_DEBUG_MIC_READY_DELAY_MS")
                        .unwrap_or_default()
                        .parse::<u64>()
                    {
                        let delay_ms = delay_ms.min(10_000);
                        if delay_ms > 0 {
                            debug!("Delaying microphone-ready cue by {delay_ms}ms for UI preview");
                            std::thread::sleep(Duration::from_millis(delay_ms));
                        }
                    }

                    if !rm_clone.is_recording_readiness_current(generation) {
                        debug!("Microphone became ready for an inactive recording");
                        return;
                    }

                    debug!("Microphone is receiving samples; recording is ready");
                    utils::emit_recording_ready(&app_clone);

                    // The start chime is a readiness cue, so it must follow the
                    // first real input callback rather than Stream::play() or a
                    // fixed delay. The helper returns immediately when feedback
                    // is disabled; mute still follows the same readiness point.
                    if rm_clone.is_recording_readiness_current(generation) {
                        play_feedback_sound_blocking(&app_clone, SoundType::Start);
                    }
                    if rm_clone.is_recording_readiness_current(generation) {
                        rm_clone.apply_mute();
                    }
                });
            }
            Err(e) => {
                debug!("Failed to start recording: {}", e);
                // No `begin` ever ran for this capture — it is only emitted
                // after `try_start_recording` succeeds, above — so there is
                // no active hub session for `hub.error()` to close; calling
                // it here would silently no-op (see its own doc comment) and
                // leave a requester that got `Response::Accepted` waiting
                // forever for the `begin`-or-`error` this same connection
                // promised it. `start_failed` is the session-less broadcast
                // that promise still needs.
                //
                // Gated on the same resolved `follow_stream_enabled` that
                // guards `begin` above: a mode whose own publication toggle
                // is off must not surface anything to followers, including a
                // failure. `mode` rides along for the same reason `begin`
                // carries it — without it a follower watching one mode could
                // misattribute a different mode's failure to itself.
                if publication_enabled {
                    if let Some(hub) = crate::follow_stream::hub(app) {
                        hub.start_failed(
                            crate::shorthand::mode::active(app).into(),
                            start_failure_code(&e),
                            &format!("{e:#}"),
                        );
                    }
                }
                // No session was allocated for this capture either (`begin`
                // never ran), so `follow_stream_session` stays `None` — there
                // is nothing for this call to return.
                recording_error = Some(e);
            }
        }

        if recording_error.is_none() {
            // Dynamically register the cancel shortcut in a separate task to avoid deadlock
            shortcut::register_cancel_shortcut(app);
        } else {
            // Starting failed (for example due to blocked microphone permissions).
            // Revert UI state so we don't stay stuck in the recording overlay.
            cancel_active_streams(app);
            set_tray_state(app, TrayIconState::Idle);
            if let Some(err) = recording_error {
                let error_type = recording_error_type(&err);
                crate::overlay::show_error_overlay(
                    app,
                    crate::shorthand::overlay_error::for_start_failure(error_type),
                    false,
                );
                // The fixed error_type only; `err` can name the device.
                if !model_missing {
                    crate::shorthand::telemetry::report_error("mic_open", Some(error_type));
                }
                // The overlay above is the fork's own error form; the notice
                // adds the window toast, tray line and footer entry that the
                // old `recording-error` event used to drive. A missing model
                // was already raised by `raise_model_load_failed`.
                if !model_missing {
                    notices::raise_without_overlay(
                        app,
                        Notice::new(recording_notice_code(&err), NoticeSource::Dictation)
                            .with_detail(format!("{err:#}")),
                    );
                }
            }
        }

        debug!(
            "TranscribeAction::start completed in {:?}",
            start_time.elapsed()
        );

        follow_stream_session
    }

    fn stop(
        &self,
        app: &AppHandle,
        binding_id: &str,
        _shortcut_str: &str,
        publication_session: Option<u64>,
    ) {
        // Prevent a slow microphone from emitting a ready event or start chime
        // after the user has already requested stop.
        app.state::<Arc<AudioRecordingManager>>()
            .invalidate_recording_readiness();

        // Unregister the cancel shortcut when transcription stops
        shortcut::unregister_cancel_shortcut(app);

        let stop_time = Instant::now();
        debug!("TranscribeAction::stop called for binding: {}", binding_id);

        let ah = app.clone();
        let rm = Arc::clone(&app.state::<Arc<AudioRecordingManager>>());
        let tm = Arc::clone(&app.state::<Arc<TranscriptionManager>>());
        let hm = Arc::clone(&app.state::<Arc<HistoryManager>>());

        set_tray_state(app, TrayIconState::Transcribing);
        // Stop should give immediate visual feedback. Live streaming can keep
        // the larger panel, but it still switches from listening to a working
        // spinner while the stream finalizes. Non-streaming paths use the
        // compact transcribing pill (None no-ops in show_*).
        let style = crate::shorthand::dictation::resolve_settings(app).overlay_style;
        // Capture this before finalizing the stream so every later working state
        // targets the same overlay that was shown for this transcription.
        let use_streaming_overlay = should_use_streaming_overlay(style, tm.is_streaming());
        let transcript_labels = get_app_transcript_translations(app);
        if use_streaming_overlay {
            tm.emit_stream_working(StreamWorkKind::Transcribing);
        } else {
            show_transcribing_overlay(app);
        }

        // Unmute before playing audio feedback so the stop sound is audible
        rm.remove_mute();

        // Play audio feedback for recording stop
        play_feedback_sound(app, SoundType::Stop);

        let binding_id = binding_id.to_string(); // Clone binding_id for the async task
        let post_process = self.post_process;
        let cancel_generation = rm.cancel_generation();

        tauri::async_runtime::spawn(async move {
            let _guard = FinishGuard(ah.clone(), Arc::clone(&tm));
            // `publication_session` is what the coordinator's
            // `Stage::Recording` carried for this exact capture (see
            // `Stage`'s doc comment in transcription_coordinator.rs) — passed
            // in as a parameter rather than read from a process-wide cell,
            // which is what previously let a *newer* capture's id silently
            // replace an older one still finishing here. Every terminal hub
            // call in this task presents this same id, including
            // `hub.finish` below, which runs synchronously on this task
            // rather than being queued onto the main thread, precisely so it
            // completes before `_guard` can drop and let the coordinator
            // admit a new capture (see the comment at that call site).
            let follow_stream_session = publication_session;
            let _follow_stream_guard = FollowStreamSessionGuard(ah.clone(), follow_stream_session);
            debug!(
                "Starting async transcription task for binding: {}",
                binding_id
            );

            let stop_recording_time = Instant::now();
            if let Some(recorded_audio) = rm.stop_recording(&binding_id, cancel_generation) {
                let system_samples = recorded_audio.system;
                // Shared with the WAV save: a second copy of a long meeting is
                // hundreds of megabytes.
                let samples = Arc::new(recorded_audio.microphone);
                // Read now: by the time transcribing ends, another take may
                // have replaced it.
                let input_silent = rm.last_input_silent();
                debug!(
                    "Recording stopped and samples retrieved in {:?}, mic samples: {}, system samples: {}",
                    stop_recording_time.elapsed(),
                    samples.len(),
                    system_samples
                );

                if rm.was_cancelled_since(cancel_generation) {
                    debug!("Transcription operation cancelled after recording stop");
                    cancel_active_streams(&ah);
                    utils::hide_recording_overlay(&ah);
                    set_tray_state(&ah, TrayIconState::Idle);
                    return;
                }

                // A system lane that failed reports no samples either, but may
                // have words already.
                if nothing_captured(samples.len(), system_samples)
                    && !ah
                        .state::<StreamTranscriptMerger>()
                        .has_dual_speaker_output(None)
                {
                    debug!("Recording produced no audio samples; skipping persistence");
                    if let (Some(hub), Some(session)) =
                        (crate::follow_stream::hub(&ah), follow_stream_session)
                    {
                        hub.no_speech(session);
                    }
                    // Tear down any streaming worker so its channel doesn't leak
                    // and block the next start_stream.
                    for manager in ah.state::<ActiveStreamManagers>().take() {
                        manager.cancel_stream();
                    }
                    ah.state::<StreamTranscriptMerger>().cancel_session();
                    finish_without_text(&ah, input_silent, 0, stop_time);
                } else {
                    // Persistence toggles: whether to keep the WAV on disk and
                    // whether to keep the transcript text in history. These
                    // govern persistence only; delivery (paste/clipboard/
                    // follow-stream) happens unconditionally below regardless
                    // of either flag.
                    let persistence_settings = crate::shorthand::dictation::resolve_settings(&ah);
                    let save_recordings = persistence_settings.save_recordings;
                    let save_transcripts = persistence_settings.save_transcripts;

                    // Save WAV concurrently with transcription
                    let sample_count = samples.len();
                    let file_name = if save_recordings {
                        format!("handy-{}.wav", chrono::Utc::now().timestamp())
                    } else {
                        String::new()
                    };
                    // The recording kept is the microphone's, so with nothing
                    // on it there is no file to keep.
                    let wav_handle = if save_recordings && sample_count > 0 {
                        let wav_path = hm.recordings_dir().join(&file_name);
                        let wav_path_for_verify = wav_path.clone();
                        let samples_for_wav = Arc::clone(&samples);
                        Some((
                            tauri::async_runtime::spawn_blocking(move || {
                                crate::audio_toolkit::save_wav_file(&wav_path, &samples_for_wav)
                            }),
                            wav_path_for_verify,
                        ))
                    } else {
                        None
                    };

                    // Transcribe concurrently with WAV save: the live decode's
                    // result when it has one (all audio was already fed to it),
                    // otherwise a batch run of the samples. A cancel is surfaced
                    // as an error, so it never starts a batch run.
                    let transcription_time = Instant::now();
                    // Finalize mic first because it owns the paste/batch fallback
                    // path. Then independently finalize the optional loopback
                    // lane; its failure must never fail or wedge the mic result.
                    let active_managers = ah.state::<ActiveStreamManagers>().take();
                    let system_manager = active_managers.get(1).cloned();
                    // Queue loopback finalize first so its decoder flush overlaps
                    // the mic finalize wait. The captured Arc remains valid even
                    // if settings or the managed optional slot change meanwhile.
                    let system_pending = system_manager
                        .as_ref()
                        .and_then(|manager| manager.begin_finalize_stream(system_samples));
                    let mic_stream_result = tm.finalize_stream_detailed(samples.len());
                    // A lane that is running always has something to finalize.
                    let system_never_ran =
                        system_manager.is_some() && system_pending.is_none() && system_samples > 0;
                    let system_stream_result = match (system_manager, system_pending) {
                        (Some(manager), Some(pending)) => manager.finish_finalize_stream(pending),
                        _ => Ok(None),
                    };
                    // Which side of the transcript is cut short, if one is. The
                    // paste raises it: a successful one clears what's there.
                    let mut missing_words = (system_never_ran
                        || system_stream_result.is_err()
                        || ah
                            .state::<StreamTranscriptMerger>()
                            .lost_system_text(&system_stream_result))
                    .then_some(NoticeCode::OthersWordsMissing);
                    if missing_words.is_none() && input_silent && samples.is_empty() {
                        missing_words = Some(NoticeCode::MicrophoneSilent);
                    }
                    let (mic_stream_result, system_stream) =
                        combine_finalize_results(mic_stream_result, system_stream_result);
                    let transcription_result = match mic_stream_result {
                        // A live result with usable text wins. An empty result
                        // (no live decode, it produced nothing, or its worker
                        // failed) falls back to a batch run of the same audio. A
                        // cancel is surfaced instead, so it never starts a batch
                        // run.
                        Ok(Some(result)) if !result.filtered.trim().is_empty() => Ok((
                            result.filtered.clone(),
                            result.language.clone(),
                            Some(result),
                        )),
                        // The live decode is already finalized above, so this
                        // is upstream's batch run of the whole recording.
                        Ok(_) if samples.is_empty() => Ok((String::new(), None, None)),
                        Ok(_) => tm
                            .transcribe_recording(Arc::unwrap_or_clone(samples))
                            .map(|Transcription { text, language }| (text, language, None)),
                        Err(err) => Err(err),
                    }
                    .or_else(|err| {
                        // The other side's transcript is finished and
                        // has nothing to do with this failure, so keep
                        // it, with whatever the live decode had of the
                        // microphone's.
                        let merger = ah.state::<StreamTranscriptMerger>();
                        let mic_text =
                            merger.mic_committed(system_stream.as_ref(), &get_settings(&ah));
                        if rm.was_cancelled_since(cancel_generation)
                            || (mic_text.trim().is_empty()
                                && !merger.has_dual_speaker_output(system_stream.as_ref()))
                        {
                            return Err(err);
                        }
                        error!("Microphone transcription failed: {err}");
                        missing_words = Some(NoticeCode::OwnWordsMissing);
                        Ok((mic_text, None, None))
                    })
                    .map(|(mic_text, language, mic_stream)| {
                        let settings = get_settings(&ah);
                        let merger = ah.state::<StreamTranscriptMerger>();
                        let merged_dual_speaker =
                            merger.has_dual_speaker_output(system_stream.as_ref());
                        let rendered = merger.render(
                            &mic_text,
                            mic_stream.as_ref(),
                            system_stream.as_ref(),
                            &settings,
                            &transcript_labels.speaker_mic,
                            &transcript_labels.speaker_system,
                        );
                        (rendered, merged_dual_speaker, language)
                    });
                    crate::shorthand::telemetry::capture_completed(
                        &ah,
                        transcription_result.is_ok(),
                    );
                    if let Err(err) = &transcription_result {
                        // A fixed reason code, never the message: the
                        // engine's text is not reviewed for what it might
                        // carry, unlike the other capture points' kinds.
                        crate::shorthand::telemetry::report_error(
                            "transcription",
                            Some(crate::shorthand::telemetry::transcription_reason(
                                &err.to_string(),
                            )),
                        );
                    }

                    // Await WAV save and verify (only when save_recordings is on)
                    let wav_saved = match wav_handle {
                        Some((handle, wav_path_for_verify)) => match handle.await {
                            Ok(Ok(())) => {
                                match crate::audio_toolkit::verify_wav_file(
                                    &wav_path_for_verify,
                                    sample_count,
                                ) {
                                    Ok(()) => true,
                                    Err(e) => {
                                        error!("WAV verification failed: {}", e);
                                        // The file is on disk but unusable and,
                                        // since wav_saved stays false below, no
                                        // history row will reference it — leaving
                                        // it in place would orphan it from every
                                        // retention policy. Remove it now.
                                        if let Err(remove_err) =
                                            std::fs::remove_file(&wav_path_for_verify)
                                        {
                                            error!(
                                                "Failed to remove unverified WAV file {}: {}",
                                                wav_path_for_verify.display(),
                                                remove_err
                                            );
                                        }
                                        false
                                    }
                                }
                            }
                            Ok(Err(e)) => {
                                error!("Failed to save WAV file: {}", e);
                                // Out of disk space partway leaves a piece of
                                // the file that no history row points to.
                                let _ = std::fs::remove_file(&wav_path_for_verify);
                                false
                            }
                            Err(e) => {
                                error!("WAV save task panicked: {}", e);
                                false
                            }
                        },
                        None => false,
                    };

                    if rm.was_cancelled_since(cancel_generation) {
                        debug!("Transcription operation cancelled before output handling");
                        utils::hide_recording_overlay(&ah);
                        set_tray_state(&ah, TrayIconState::Idle);
                        return;
                    }

                    // Shared by both branches below: the WAV's file name when
                    // one was actually saved, otherwise empty.
                    let history_file_name = if wav_saved { file_name } else { String::new() };

                    match transcription_result {
                        Ok((transcription, merged_dual_speaker, language)) => {
                            debug!(
                                "Transcription completed in {:?}: '{}'",
                                transcription_time.elapsed(),
                                utils::redact_text(&transcription)
                            );

                            if post_process {
                                if use_streaming_overlay {
                                    tm.emit_stream_working(StreamWorkKind::Polishing);
                                } else {
                                    show_processing_overlay(&ah);
                                }
                            }
                            let Some(processed) = complete_unless_cancelled(
                                process_transcription_output(&ah, &transcription, post_process),
                                || rm.was_cancelled_since(cancel_generation),
                            )
                            .await
                            else {
                                debug!("Transcription operation cancelled during output handling");
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            };

                            if rm.was_cancelled_since(cancel_generation) {
                                debug!("Transcription operation cancelled before paste");
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            }

                            // Save to history when either artifact is being kept:
                            // the WAV (wav_saved) or the transcript text
                            // (save_transcripts). The unkept side is stored empty.
                            // With no microphone audio and no words from the
                            // others there is nothing worth a history row.
                            let nothing_heard = sample_count == 0 && transcription.is_empty();
                            if (wav_saved || save_transcripts) && !nothing_heard {
                                let history_text = if save_transcripts {
                                    transcription
                                } else {
                                    String::new()
                                };
                                let (history_post_processed, history_prompt) =
                                    gated_post_processed_fields(
                                        save_transcripts,
                                        processed.post_processed_text.clone(),
                                        processed.post_process_prompt.clone(),
                                    );
                                if let Err(err) = hm.save_entry(
                                    history_file_name,
                                    history_text,
                                    post_process,
                                    history_post_processed,
                                    history_prompt,
                                    language,
                                ) {
                                    error!("Failed to save history entry: {}", err);
                                }
                            }

                            if rm.was_cancelled_since(cancel_generation) {
                                debug!("Transcription operation cancelled before paste");
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            }

                            // Publish the terminal here, synchronously, before the
                            // hook runs and before this async block returns — not from
                            // inside the paste thread spawned below. `_guard`
                            // (`FinishGuard`) is what tells the coordinator the pipeline
                            // is free to admit a new capture, and it only drops once
                            // this async block actually returns. Spawning the paste
                            // thread does not wait for it; when `hub.finish` ran
                            // inside it, the guard could drop — and a rapid next
                            // capture's `hub.begin` could run — before the thread had
                            // got that far. `begin` would then find this session's
                            // `ActiveSession` still open, treat it as orphaned, and
                            // force-cancel it: the delayed `hub.finish` then found the
                            // session already replaced and silently dropped as stale
                            // (see `finish_with`), so a transcript that actually
                            // completed reached the wire as `cancel` instead of `final`.
                            // Calling it here closes the session before the guard can
                            // drop and a next capture can ever be admitted.
                            //
                            // It also goes ahead of the hook. A hook can run for 30
                            // seconds, longer than a follower waits for the terminal
                            // (shorthand-core's `drainTimeoutMs` is 10), and followers
                            // get the text as produced, so the hook has nothing to add.
                            // Publishing first also means a cancel during the hook
                            // finds the session already final.
                            let produced_text = processed.final_text.clone();
                            if let (Some(hub), Some(session)) =
                                (crate::follow_stream::hub(&ah), follow_stream_session)
                            {
                                if produced_text.is_empty() {
                                    hub.no_speech(session);
                                } else {
                                    let speaker = (!merged_dual_speaker).then_some(Speaker::Me);
                                    hub.finish(session, speaker, &produced_text);
                                }
                            }

                            // The mode cell records "the mode of the most recently
                            // started capture" and is never cleared (see
                            // shorthand::mode), so it is only guaranteed correct for
                            // the capture in flight at the moment it is read. The
                            // paste thread below can run after a new capture has begun
                            // and overwritten the cell, so resolve settings now, while
                            // the cell still reflects this capture, and move the
                            // snapshot into the thread instead of letting `paste()`
                            // re-read a cell that may by then belong to a different
                            // capture.
                            let paste_settings = crate::shorthand::dictation::resolve_settings(&ah);

                            // The user's hook only changes what gets pasted; history
                            // above and the follow-stream transcript keep the text as
                            // produced. With no paste method nothing is typed, so the
                            // hook would only delay the pipeline, unless the text is
                            // still copied: `clipboard::paste()` runs its
                            // CopyToClipboard tail even under `PasteMethod::None`, and
                            // that writes the hook's output.
                            let nothing_pasted = paste_settings.paste_method
                                == crate::settings::PasteMethod::None
                                && paste_settings.clipboard_handling
                                    != crate::settings::ClipboardHandling::CopyToClipboard;
                            let final_text = if nothing_pasted {
                                processed.final_text
                            } else {
                                let Some(hooked) = complete_unless_cancelled(
                                    crate::transcription_hook::apply(&ah, processed.final_text),
                                    || rm.was_cancelled_since(cancel_generation),
                                )
                                .await
                                else {
                                    debug!("Transcription operation cancelled during hook");
                                    utils::hide_recording_overlay(&ah);
                                    set_tray_state(&ah, TrayIconState::Idle);
                                    return;
                                };
                                hooked
                            };

                            if final_text.is_empty() {
                                // Nothing to paste. A hook that returns nothing only
                                // cancels the paste; followers already have the text.
                                finish_without_text(&ah, input_silent, sample_count, stop_time);
                            } else {
                                let ah_clone = ah.clone();
                                let paste_time = Instant::now();
                                let post_process_failed = processed.post_process_failed;
                                let rm_for_paste = Arc::clone(&rm);
                                // Taken before the paste thread exists, and so
                                // before the next session can start.
                                let session = RECORDING_SESSION.load(Ordering::SeqCst);
                                // Off the main thread: paste sleeps between steps, and a
                                // paste into Handy's own windows needs the main thread free.
                                std::thread::Builder::new()
                                    .name("paste".into())
                                    .spawn(move || {
                                        if rm_for_paste.was_cancelled_since(cancel_generation) {
                                            debug!(
                                                "Transcription operation cancelled before paste"
                                            );
                                            utils::hide_recording_overlay(&ah_clone);
                                            set_tray_state(&ah_clone, TrayIconState::Idle);
                                            return;
                                        }

                                        // A new session may have taken over the
                                        // UI while this paste ran.
                                        let owns_ui =
                                            || RECORDING_SESSION.load(Ordering::SeqCst) == session;
                                        let (outcome, notice) = match utils::paste(
                                            final_text,
                                            ah_clone.clone(),
                                            paste_settings,
                                        ) {
                                            Ok(utils::PasteOutcome::Pasted) => {
                                                debug!(
                                                    "Text pasted successfully in {:?}",
                                                    paste_time.elapsed()
                                                );
                                                // Leave a newer session's notice alone.
                                                if owns_ui() {
                                                    notices::clear(
                                                        &ah_clone,
                                                        NoticeSource::Dictation,
                                                    );
                                                }
                                                let notice = missing_words
                                                    .or(post_process_failed
                                                        .then_some(NoticeCode::PostProcessFailed))
                                                    .map(|code| Notice {
                                                        // The transcript is out, whatever is
                                                        // missing from it.
                                                        level: NoticeLevel::Warning,
                                                        ..Notice::new(code, NoticeSource::Dictation)
                                                    });
                                                (TranscriptionOutcome::Typed, notice)
                                            }
                                            Ok(utils::PasteOutcome::Blocked) => (
                                                TranscriptionOutcome::Failed,
                                                Some(Notice::new(
                                                    NoticeCode::PasteBlockedElevated,
                                                    NoticeSource::Dictation,
                                                )),
                                            ),
                                            Err(e) => {
                                                error!("Failed to paste transcription: {}", e);
                                                (
                                                    TranscriptionOutcome::Failed,
                                                    Some(Notice::new(
                                                        NoticeCode::PasteFailed,
                                                        NoticeSource::Dictation,
                                                    )),
                                                )
                                            }
                                        };
                                        match (owns_ui(), notice) {
                                            (true, Some(notice)) => {
                                                notices::raise(&ah_clone, notice)
                                            }
                                            (true, None) => {
                                                utils::hide_recording_overlay(&ah_clone)
                                            }
                                            (false, Some(notice)) => {
                                                notices::raise_without_overlay(&ah_clone, notice)
                                            }
                                            (false, None) => {}
                                        }
                                        if owns_ui() {
                                            set_tray_state(&ah_clone, TrayIconState::Idle);
                                        }
                                        emit_transcription_complete(
                                            &ah_clone,
                                            outcome,
                                            sample_count,
                                            stop_time,
                                        );
                                    })
                                    .map(|_| ())
                                    .unwrap_or_else(|e| {
                                        error!("Failed to start the paste thread: {:?}", e);
                                        utils::hide_recording_overlay(&ah);
                                        set_tray_state(&ah, TrayIconState::Idle);
                                        emit_transcription_complete(
                                            &ah,
                                            TranscriptionOutcome::Failed,
                                            sample_count,
                                            stop_time,
                                        );
                                    });
                            }
                        }
                        Err(err) => {
                            if rm.was_cancelled_since(cancel_generation) {
                                debug!(
                                    "Transcription operation cancelled after transcription error"
                                );
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            }

                            error!("Transcription failed: {}", err);
                            let error_message = err.to_string();
                            if let (Some(hub), Some(session)) =
                                (crate::follow_stream::hub(&ah), follow_stream_session)
                            {
                                hub.error(session, &error_message);
                            }
                            // The overlay error below is the fork's own form; this
                            // adds the window toast, tray line and footer entry.
                            notices::raise_without_overlay(
                                &ah,
                                Notice::new(
                                    NoticeCode::TranscriptionFailed,
                                    NoticeSource::Dictation,
                                )
                                .with_detail(error_message),
                            );
                            // Save entry with empty text so user can retry
                            let mut in_history = false;
                            if wav_saved || save_transcripts {
                                match hm.save_entry(
                                    history_file_name,
                                    String::new(),
                                    post_process,
                                    None,
                                    None,
                                    None,
                                ) {
                                    Ok(_) => in_history = true,
                                    Err(save_err) => {
                                        error!("Failed to save failed history entry: {}", save_err);
                                    }
                                }
                            }
                            crate::overlay::show_error_overlay(
                                &ah,
                                crate::shorthand::overlay_error::for_transcription_reason(
                                    crate::shorthand::telemetry::transcription_reason(
                                        &err.to_string(),
                                    ),
                                ),
                                wav_saved && in_history,
                            );
                            set_tray_state(&ah, TrayIconState::Idle);
                            emit_transcription_complete(
                                &ah,
                                TranscriptionOutcome::Failed,
                                sample_count,
                                stop_time,
                            );
                        }
                    }
                }
            } else {
                debug!("No samples retrieved from recording stop");
                if let (Some(hub), Some(session)) =
                    (crate::follow_stream::hub(&ah), follow_stream_session)
                {
                    hub.no_speech(session);
                }
                // Tear down any streaming worker so its channel doesn't leak.
                cancel_active_streams(&ah);
                utils::hide_recording_overlay(&ah);
                set_tray_state(&ah, TrayIconState::Idle);
                if !rm.was_cancelled_since(cancel_generation) {
                    emit_transcription_complete(&ah, TranscriptionOutcome::Empty, 0, stop_time);
                }
            }
        });

        debug!(
            "TranscribeAction::stop completed in {:?}",
            stop_time.elapsed()
        );
    }
}

// Cancel Action
struct CancelAction;

impl ShortcutAction for CancelAction {
    fn start(
        &self,
        app: &AppHandle,
        _binding_id: &str,
        _shortcut_str: &str,
        _publication_enabled: Option<bool>,
    ) -> Option<u64> {
        utils::cancel_current_operation(app);
        None
    }

    fn stop(
        &self,
        _app: &AppHandle,
        _binding_id: &str,
        _shortcut_str: &str,
        _publication_session: Option<u64>,
    ) {
        // Nothing to do on stop for cancel
    }
}

// Test Action
struct TestAction;

impl ShortcutAction for TestAction {
    fn start(
        &self,
        app: &AppHandle,
        binding_id: &str,
        shortcut_str: &str,
        _publication_enabled: Option<bool>,
    ) -> Option<u64> {
        log::info!(
            "Shortcut ID '{}': Started - {} (App: {})", // Changed "Pressed" to "Started" for consistency
            binding_id,
            shortcut_str,
            app.package_info().name
        );
        None
    }

    fn stop(
        &self,
        app: &AppHandle,
        binding_id: &str,
        shortcut_str: &str,
        _publication_session: Option<u64>,
    ) {
        log::info!(
            "Shortcut ID '{}': Stopped - {} (App: {})", // Changed "Released" to "Stopped" for consistency
            binding_id,
            shortcut_str,
            app.package_info().name
        );
    }
}

// Static Action Map
pub static ACTION_MAP: Lazy<HashMap<String, Arc<dyn ShortcutAction>>> = Lazy::new(|| {
    let mut map = HashMap::new();
    map.insert(
        "transcribe".to_string(),
        Arc::new(TranscribeAction {
            post_process: false,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "transcribe_with_post_process".to_string(),
        Arc::new(TranscribeAction { post_process: true }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "dictate".to_string(),
        Arc::new(TranscribeAction {
            post_process: false,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "dictate_with_post_process".to_string(),
        Arc::new(TranscribeAction { post_process: true }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "assisted_notes".to_string(),
        Arc::new(TranscribeAction {
            post_process: false,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "assisted_notes_with_post_process".to_string(),
        Arc::new(TranscribeAction { post_process: true }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "cancel".to_string(),
        Arc::new(CancelAction) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "test".to_string(),
        Arc::new(TestAction) as Arc<dyn ShortcutAction>,
    );
    map
});

#[cfg(test)]
mod tests {
    use super::{
        combine_finalize_results, complete_unless_cancelled, gated_post_processed_fields,
        is_blank_transcription, non_blank_post_processed_text, nothing_captured,
        post_process_with_key, should_use_streaming_overlay, start_failure_code,
        strip_invisible_chars, strip_think_block, PostProcessOutcome,
    };
    use crate::follow_stream::StartFailureCode;
    use crate::settings::{get_default_settings, AppSettings, OverlayStyle};
    use std::future;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    /// Settings that run unstructured post-processing against `base_url`.
    fn post_process_settings(base_url: &str) -> AppSettings {
        let mut settings = get_default_settings();
        let provider = settings
            .post_process_providers
            .iter_mut()
            .find(|provider| provider.id == settings.post_process_provider_id)
            .expect("the default provider exists");
        provider.base_url = base_url.to_string();
        provider.supports_structured_output = false;
        let provider_id = provider.id.clone();
        settings
            .post_process_models
            .insert(provider_id, "model".to_string());
        settings.post_process_selected_prompt_id =
            settings.post_process_prompts.first().map(|p| p.id.clone());
        settings
    }

    /// Answers one chat completion request with `body`, and returns its URL.
    fn serve_once(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 8192];
            let _ = stream.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        format!("http://{address}")
    }

    fn run_post_process(settings: &AppSettings, transcription: &str) -> PostProcessOutcome {
        tauri::async_runtime::block_on(post_process_with_key(settings, transcription, |_| {
            Ok(String::new())
        }))
    }

    #[test]
    fn a_meeting_where_only_the_others_spoke_is_not_empty() {
        assert!(nothing_captured(0, 0));
        assert!(!nothing_captured(0, 16_000 * 60));
        assert!(!nothing_captured(16_000, 0));
    }

    #[test]
    fn blank_speech_is_skipped_but_missing_setup_failed() {
        let settings = post_process_settings("http://127.0.0.1:1");
        assert_eq!(
            run_post_process(&settings, "  "),
            PostProcessOutcome::Skipped
        );

        let mut settings = post_process_settings("http://127.0.0.1:1");
        settings.post_process_models.clear();
        assert_eq!(
            run_post_process(&settings, "hello"),
            PostProcessOutcome::Failed
        );
    }

    #[test]
    fn a_post_processing_reply_is_done() {
        let url = serve_once(r#"{"choices":[{"message":{"content":"polished"}}]}"#);
        assert_eq!(
            run_post_process(&post_process_settings(&url), "hello"),
            PostProcessOutcome::Done("polished".to_string())
        );
    }

    #[test]
    fn a_post_processing_reply_with_no_content_failed() {
        let url = serve_once(r#"{"choices":[]}"#);
        assert_eq!(
            run_post_process(&post_process_settings(&url), "hello"),
            PostProcessOutcome::Failed
        );
    }

    #[test]
    fn blank_transcription_is_detected() {
        assert!(is_blank_transcription(""));
        assert!(is_blank_transcription("   "));
        assert!(is_blank_transcription("\t\n  \r\n"));
    }

    #[test]
    fn non_blank_transcription_is_kept() {
        assert!(!is_blank_transcription("hello"));
        assert!(!is_blank_transcription("  hello  "));
    }

    #[test]
    fn recording_start_failures_without_a_microphone_kind_are_capture_failures() {
        // A recorder error the wire has no code for: the request is rejected
        // before any device opens. Permission and missing-device kinds map
        // through `recording_error_type`, whose notice-code mapping is tested in
        // `shorthand::overlay_error`: those kinds can't be built without a device.
        let config = handy_recorder::RecorderConfig {
            sample_rate: Some(0),
            ..handy_recorder::RecorderConfig::speech()
        };
        let recorder_error =
            match handy_recorder::Recorder::<handy_recorder::CollectingSink>::open(config) {
                Err(error) => anyhow::Error::new(error).context("Failed to start recorder"),
                Ok(_) => panic!("a 0 Hz output rate should be rejected"),
            };
        assert_eq!(
            start_failure_code(&recorder_error),
            StartFailureCode::AudioCaptureFailed
        );
        assert_eq!(
            start_failure_code(&anyhow::anyhow!("No model can transcribe the recording")),
            StartFailureCode::AudioCaptureFailed
        );
    }

    #[test]
    fn blank_post_processed_text_is_rejected() {
        for text in ["", "   ", "\t\n\r\n", "\u{00A0}\u{2003}"] {
            assert_eq!(non_blank_post_processed_text(text.to_string()), None);
        }
    }

    #[test]
    fn cleaned_empty_post_processed_text_is_rejected() {
        for text in [
            "\u{200B}\u{200C}\u{200D}\u{FEFF}",
            "<think>reasoning only</think>",
            "<think>reasoning only</think>\n\u{200B} ",
        ] {
            let text = strip_invisible_chars(strip_think_block(text));
            assert_eq!(non_blank_post_processed_text(text), None);
        }
    }

    #[test]
    fn non_blank_post_processed_text_is_preserved() {
        for text in ["Cleaned text.", "  정리된 문장입니다.\n", "0"] {
            assert_eq!(
                non_blank_post_processed_text(text.to_string()),
                Some(text.to_string())
            );
        }
    }

    #[test]
    fn completed_operation_returns_its_output() {
        let result = tauri::async_runtime::block_on(complete_unless_cancelled(
            future::ready("done"),
            || false,
        ));

        assert_eq!(result, Some("done"));
    }

    #[test]
    fn pending_operation_stops_after_cancellation() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_thread = Arc::clone(&cancelled);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            cancelled_for_thread.store(true, Ordering::Release);
        });

        let result = tauri::async_runtime::block_on(complete_unless_cancelled(
            future::pending::<()>(),
            || cancelled.load(Ordering::Acquire),
        ));

        cancel_thread.join().unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn leading_think_block_is_stripped() {
        assert_eq!(
            strip_think_block("<think>pondering...</think>Cleaned text."),
            "Cleaned text."
        );
        assert_eq!(
            strip_think_block("  \n<think>multi\nline</think>\n  Cleaned text."),
            "Cleaned text."
        );
    }

    #[test]
    fn content_without_think_block_is_unchanged() {
        assert_eq!(strip_think_block("Cleaned text."), "Cleaned text.");
        assert_eq!(
            strip_think_block("Mentions <think> mid-sentence."),
            "Mentions <think> mid-sentence."
        );
        // Unclosed block: leave untouched rather than guess
        assert_eq!(
            strip_think_block("<think>never closed"),
            "<think>never closed"
        );
    }

    #[test]
    fn live_overlay_uses_streaming_states_only_for_streaming_models() {
        assert!(should_use_streaming_overlay(OverlayStyle::Live, true));
        assert!(!should_use_streaming_overlay(OverlayStyle::Live, false));
        assert!(!should_use_streaming_overlay(OverlayStyle::Minimal, true));
        assert!(!should_use_streaming_overlay(OverlayStyle::None, true));
    }

    #[test]
    fn loopback_finalize_error_preserves_successful_mic_result() {
        let (mic, system) = combine_finalize_results::<_, String>(
            Ok("microphone text"),
            Err(anyhow::anyhow!("loopback failed")),
        );
        assert_eq!(mic.unwrap(), "microphone text");
        assert_eq!(system, None);
    }

    #[test]
    fn post_processed_fields_pass_through_when_transcripts_are_saved() {
        let (text, prompt) = gated_post_processed_fields(
            true,
            Some("polished".to_string()),
            Some("prompt template".to_string()),
        );
        assert_eq!(text.as_deref(), Some("polished"));
        assert_eq!(prompt.as_deref(), Some("prompt template"));
    }

    #[test]
    fn post_processed_fields_are_emptied_when_transcripts_are_off() {
        let (text, prompt) = gated_post_processed_fields(
            false,
            Some("polished".to_string()),
            Some("prompt template".to_string()),
        );
        assert_eq!(text, None);
        assert_eq!(prompt, None);
    }
}
