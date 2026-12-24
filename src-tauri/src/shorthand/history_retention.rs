//! Fork-only: tells the History settings how much a change to the retention
//! settings would delete, because applying one deletes at once. See
//! `src/shorthand/history/useHistoryRetention.ts`.

use std::sync::Arc;

use tauri::State;

use crate::managers::history::HistoryManager;
use crate::settings::RecordingRetentionPeriod;

/// Reads the period as the settings store spells it, such as `days3`.
fn parse_period(period: &str) -> Result<RecordingRetentionPeriod, String> {
    serde_json::from_value(serde_json::Value::String(period.to_string()))
        .map_err(|_| format!("Invalid retention period: {}", period))
}

/// How many history entries these settings would delete if applied now.
/// Deletes nothing.
#[tauri::command]
#[specta::specta]
pub async fn count_history_entries_to_delete(
    history_manager: State<'_, Arc<HistoryManager>>,
    period: String,
    limit: usize,
) -> Result<usize, String> {
    history_manager
        .count_entries_to_clean_up(parse_period(&period)?, limit)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_period_the_settings_page_sends() {
        use RecordingRetentionPeriod::*;
        for (name, period) in [
            ("never", Never),
            ("preserve_limit", PreserveLimit),
            ("days3", Days3),
            ("weeks2", Weeks2),
            ("months3", Months3),
        ] {
            assert_eq!(parse_period(name), Ok(period));
        }
        assert!(parse_period("sometimes").is_err());
    }
}
