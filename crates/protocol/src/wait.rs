//! Unified wait primitive shared by `send_input`, `run_command` and `wait_for`.

use serde::{Deserialize, Serialize};

use crate::{ValidationError, check_range};

pub const DEFAULT_TIMEOUT_MS: u32 = 10_000;
pub const MIN_TIMEOUT_MS: u32 = 500;
/// Hard upper bound: no wait may ever exceed this.
pub const MAX_TIMEOUT_MS: u32 = 120_000;
pub const MAX_FIXED_MS: u32 = 30_000;
pub const DEFAULT_IDLE_MS: u32 = 500;
pub const MIN_IDLE_MS: u32 = 100;
pub const MAX_IDLE_MS: u32 = 10_000;
/// Upper bound on regex source length to keep compilation cost O(1).
pub const MAX_REGEX_LEN: usize = 1024;

/// Wait strategy mode: `none`, `fixed_ms`, `idle` (default), or `regex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WaitMode {
    None,
    FixedMs,
    #[default]
    Idle,
    Regex,
}

/// Post-action wait config; defaults to `idle` (500ms) with a 10000ms ceiling. See `zelcage-guide` prompt for full semantics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WaitConfig {
    /// Wait mode (default: `idle`).
    #[serde(default)]
    pub mode: WaitMode,
    /// Fixed delay in ms (0..=30000); required when `mode` is `fixed_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 0, max = 30_000)))]
    pub fixed_ms: Option<u32>,
    /// Quiet window in ms (100..=10000, default 500) for `mode = "idle"`.
    #[serde(default = "default_idle_ms")]
    #[cfg_attr(feature = "schema", schemars(range(min = 100, max = 10_000)))]
    pub idle_ms: u32,
    /// Rust regex (<=1024 bytes); required when `mode` is `regex`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    /// Hard wait ceiling in ms (500..=120000, default 10000).
    #[serde(default = "default_timeout_ms")]
    #[cfg_attr(feature = "schema", schemars(range(min = 500, max = 120_000)))]
    pub timeout_ms: u32,
}

const fn default_idle_ms() -> u32 {
    DEFAULT_IDLE_MS
}
const fn default_timeout_ms() -> u32 {
    DEFAULT_TIMEOUT_MS
}

impl Default for WaitConfig {
    fn default() -> Self {
        Self {
            mode: WaitMode::Idle,
            fixed_ms: None,
            idle_ms: DEFAULT_IDLE_MS,
            regex: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

impl WaitConfig {
    /// Boundary validation. Internal code may assume a validated config.
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_range(
            "timeout_ms",
            self.timeout_ms,
            MIN_TIMEOUT_MS,
            MAX_TIMEOUT_MS,
        )?;
        check_range("idle_ms", self.idle_ms, MIN_IDLE_MS, MAX_IDLE_MS)?;
        match self.mode {
            WaitMode::None | WaitMode::Idle => {}
            WaitMode::FixedMs => {
                let Some(ms) = self.fixed_ms else {
                    return Err(ValidationError::new(
                        "fixed_ms",
                        "required when mode = fixed_ms",
                    ));
                };
                check_range("fixed_ms", ms, 0, MAX_FIXED_MS)?;
            }
            WaitMode::Regex => {
                let Some(re) = self.regex.as_deref() else {
                    return Err(ValidationError::new("regex", "required when mode = regex"));
                };
                if re.is_empty() || re.len() > MAX_REGEX_LEN {
                    return Err(ValidationError::new(
                        "regex",
                        format!("length must be in [1, {MAX_REGEX_LEN}]"),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Outcome of a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WaitStatus {
    None,
    Completed,
    Idle,
    Matched,
    Timeout,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_from_minimal_json() {
        let w: WaitConfig = serde_json::from_str(r#"{"mode":"idle"}"#).unwrap();
        assert_eq!(w.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(w.idle_ms, DEFAULT_IDLE_MS);
        w.validate().unwrap();
    }

    #[test]
    fn rejects_unbounded_timeout() {
        let w = WaitConfig {
            timeout_ms: MAX_TIMEOUT_MS + 1,
            ..WaitConfig::default()
        };
        assert_eq!(w.validate().unwrap_err().field, "timeout_ms");
    }

    #[test]
    fn regex_mode_requires_pattern() {
        let w = WaitConfig {
            mode: WaitMode::Regex,
            ..WaitConfig::default()
        };
        assert_eq!(w.validate().unwrap_err().field, "regex");
    }
}
