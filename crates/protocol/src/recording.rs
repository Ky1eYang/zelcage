//! Session recording metadata and GIF export request contracts.
//!
//! Pure data types shared by Gateway and Web UI (no IO, no async).

use serde::{Deserialize, Serialize};

use crate::{SessionId, ValidationError, check_range};

pub const MAX_FONT_FAMILY_LEN: usize = 256;
pub const MIN_IDLE_TIME_LIMIT_SECS: f64 = 0.1;
pub const MAX_IDLE_TIME_LIMIT_SECS: f64 = 60.0;
pub const MIN_GIF_SPEED: f64 = 0.25;
pub const MAX_GIF_SPEED: f64 = 4.0;
pub const MIN_GIF_FONT_SIZE: u8 = 8;
pub const MAX_GIF_FONT_SIZE: u8 = 36;

/// Lifecycle status of a session's asciicast v2 `.cast` recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    Recording,
    Completed,
    Truncated,
    Failed,
}

impl RecordingStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Completed => "completed",
            Self::Truncated => "truncated",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "recording" => Self::Recording,
            "truncated" => Self::Truncated,
            "failed" => Self::Failed,
            _ => Self::Completed,
        }
    }
}

/// Persisted and live-augmented summary of a `.cast` recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecordingSummary {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub workspace: String,
    pub status: RecordingStatus,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub max_cols: u16,
    pub max_rows: u16,
    pub size_bytes: u64,
    pub duration_ms: u64,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    pub truncated: bool,
}

/// Request payload for `POST /api/recordings/{id}/gif`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GifExportRequest {
    /// When `true`, injects ANSI clear-screen (`\x1b[2J`) after resize events
    /// that shrink the terminal (`cols` or `rows` decrease) to mitigate edge artifacts.
    #[serde(default)]
    pub clear_on_shrink: bool,
    /// Cap idle pauses between frames in seconds (0.1..=60.0, default 2.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_time_limit: Option<f64>,
    /// Optional Nerd Font / monospace font family override for `agg --font-family`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    /// Font size in pixels for `agg --font-size` (8..=36, default 14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u8>,
    /// Playback speed multiplier for `agg --speed` (0.25..=4.0, default 1.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
}

impl Default for GifExportRequest {
    fn default() -> Self {
        Self {
            clear_on_shrink: false,
            idle_time_limit: Some(2.0),
            font_family: None,
            font_size: None,
            speed: None,
        }
    }
}

impl GifExportRequest {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(idle) = self.idle_time_limit {
            if !idle.is_finite() {
                return Err(ValidationError::new(
                    "idle_time_limit",
                    "must be a finite number",
                ));
            }
            check_range(
                "idle_time_limit",
                idle,
                MIN_IDLE_TIME_LIMIT_SECS,
                MAX_IDLE_TIME_LIMIT_SECS,
            )?;
        }
        if let Some(font) = &self.font_family
            && (font.len() > MAX_FONT_FAMILY_LEN
                || font.contains('\0')
                || font.contains('\n')
                || font.contains('\r'))
        {
            return Err(ValidationError::new(
                "font_family",
                format!("must be at most {MAX_FONT_FAMILY_LEN} bytes without control newlines/NUL"),
            ));
        }
        if let Some(size) = self.font_size {
            check_range("font_size", size, MIN_GIF_FONT_SIZE, MAX_GIF_FONT_SIZE)?;
        }
        if let Some(speed) = self.speed {
            if !speed.is_finite() {
                return Err(ValidationError::new("speed", "must be a finite number"));
            }
            check_range("speed", speed, MIN_GIF_SPEED, MAX_GIF_SPEED)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_export_request_validation() {
        assert!(GifExportRequest::default().validate().is_ok());
        assert!(
            GifExportRequest {
                idle_time_limit: Some(f64::NAN),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GifExportRequest {
                idle_time_limit: Some(0.01),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GifExportRequest {
                font_family: Some("JetBrainsMono Nerd Font\n".into()),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GifExportRequest {
                font_size: Some(6),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GifExportRequest {
                speed: Some(10.0),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn recording_status_roundtrip() {
        for s in [
            RecordingStatus::Recording,
            RecordingStatus::Completed,
            RecordingStatus::Truncated,
            RecordingStatus::Failed,
        ] {
            assert_eq!(RecordingStatus::parse(s.as_str()), s);
        }
    }
}
