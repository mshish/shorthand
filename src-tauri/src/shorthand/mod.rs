//! Fork-only dictation-mode feature: an active-mode cell plus the settings
//! and resolvers it gates. See
//! docs/superpowers/specs/2026-08-20-shorthand-dictation-mode-design.md.

pub mod assisted_notes;
pub mod capture_command;
pub mod continue_notes;
pub mod credentials;
pub mod dictation;
pub mod google;
pub mod history_retention;
pub mod live_type;
pub mod mode;
pub mod msix;
pub mod notecraft;
mod notes_transcript;
pub mod obsidian;
pub mod overlay_error;
pub mod overlay_fit;
pub mod request_socket;
pub mod telemetry;
pub mod tray_modes;
