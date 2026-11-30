//! Shared shortcut event handling logic
//!
//! This module contains the common logic for handling shortcut events,
//! used by both the Tauri and handy-keys implementations.

use log::warn;
use std::sync::Arc;
use tauri::{AppHandle, Manager};

use crate::actions::ACTION_MAP;
use crate::managers::audio::AudioRecordingManager;
use crate::settings::get_settings;
use crate::transcription_coordinator::is_transcribe_binding;
use crate::TranscriptionCoordinator;

/// Handle a shortcut event from either implementation.
///
/// This function contains the shared logic for:
/// - Looking up the action in ACTION_MAP
/// - Handling the cancel binding (only fires when recording)
/// - Routing transcribe bindings to the coordinator, which applies the
///   configured activation mode (toggle / push-to-talk / hold-or-toggle)
///
/// # Arguments
/// * `app` - The Tauri app handle
/// * `binding_id` - The ID of the binding (e.g., "transcribe", "cancel")
/// * `hotkey_string` - The string representation of the hotkey
/// * `is_pressed` - Whether this is a key press (true) or release (false)
pub fn handle_shortcut_event(
    app: &AppHandle,
    binding_id: &str,
    hotkey_string: &str,
    is_pressed: bool,
) {
    // Fork: the live-typing shortcut has its own activation logic.
    if binding_id == crate::shorthand::live_type::BINDING_ID {
        crate::shorthand::live_type::on_shortcut(app, is_pressed);
        return;
    }
    // Fork: arms the next meeting to continue in the last Google Doc.
    if binding_id == crate::shorthand::google::rollover::CONTINUE_BINDING_ID {
        crate::shorthand::google::rollover::on_continue_shortcut(app, is_pressed);
        return;
    }

    let settings = get_settings(app);

    // Transcribe bindings are handled by the coordinator.
    if is_transcribe_binding(binding_id) {
        if let Some(coordinator) = app.try_state::<TranscriptionCoordinator>() {
            let activation =
                crate::shorthand::dictation::resolve_shortcut_activation(&settings, binding_id);
            coordinator.send_input(
                binding_id,
                hotkey_string,
                is_pressed,
                activation,
                std::time::Duration::from_millis(settings.hold_threshold_ms),
            );
        } else {
            warn!("TranscriptionCoordinator is not initialized");
        }
        return;
    }

    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!(
            "No action defined in ACTION_MAP for shortcut ID '{}'. Shortcut: '{}', Pressed: {}",
            binding_id, hotkey_string, is_pressed
        );
        return;
    };

    // Cancel binding: only fires when recording and key is pressed
    if binding_id == "cancel" {
        let audio_manager = app.state::<Arc<AudioRecordingManager>>();
        if audio_manager.is_recording() && is_pressed {
            action.start(app, binding_id, hotkey_string, None);
        }
        return;
    }

    // Remaining bindings (e.g. "test") use simple start/stop on press/release.
    // Neither ever carries a follow-stream session -- only the coordinator's
    // `Stage` does, and these bindings bypass it entirely. Likewise no
    // pre-decided publication value: only `decide_explicit_capture` in
    // transcription_coordinator.rs ever has one (see `ShortcutAction::start`).
    if is_pressed {
        action.start(app, binding_id, hotkey_string, None);
    } else {
        action.stop(app, binding_id, hotkey_string, None);
    }
}
