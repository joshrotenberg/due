//! Transport-independent provider identities and requested settings.

use std::{
    fmt,
    str::FromStr,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// Native CLI providing a worker's conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Claude Code through claude-wrapper.
    Claude,
    /// Codex through codex-wrapper.
    Codex,
}

impl Provider {
    /// Native executable's default name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// Parse the shared spelling without regard to ASCII case.
    /// Returns an error for an unrecognized value.
    pub fn parse_ignore_case(value: &str) -> Result<Self, String> {
        Self::parse_with_case(value, true)
    }

    fn parse_with_case(value: &str, ignore_case: bool) -> Result<Self, String> {
        [Self::Claude, Self::Codex]
            .into_iter()
            .find(|p| {
                p.as_str() == value || (ignore_case && p.as_str().eq_ignore_ascii_case(value))
            })
            .ok_or_else(|| format!("invalid provider {value:?}; expected claude or codex"))
    }
}

impl FromStr for Provider {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse_with_case(value, false)
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Sandboxed access for a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Access {
    /// Read files and run sandboxed commands.
    Read,
    /// Also edit files in the working directory.
    Edit,
}

impl Access {
    pub(crate) fn selection(access: Option<Self>) -> &'static str {
        access.map_or("inherit", Self::as_str)
    }

    /// Shared native-independent spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
        }
    }

    /// Parse the shared spelling without regard to ASCII case.
    /// Returns an error for an unrecognized value.
    pub fn parse_ignore_case(value: &str) -> Result<Self, String> {
        Self::parse_with_case(value, true)
    }

    fn parse_with_case(value: &str, ignore_case: bool) -> Result<Self, String> {
        [Self::Read, Self::Edit]
            .into_iter()
            .find(|mode| {
                mode.as_str() == value || (ignore_case && mode.as_str().eq_ignore_ascii_case(value))
            })
            .ok_or_else(|| format!("invalid access {value:?}, expected read or edit"))
    }
}

impl FromStr for Access {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse_with_case(value, false)
    }
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Environment inheritance policy for a one-shot run with sandboxed access.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvMode {
    /// Remove secret-looking names and values.
    #[default]
    Filter,
    /// Keep a fixed baseline and selected provider variables.
    Allowlist,
}

impl FromStr for EnvMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "filter" => Ok(Self::Filter),
            "allowlist" => Ok(Self::Allowlist),
            _ => Err(format!(
                "invalid environment mode {value:?}, expected filter or allowlist"
            )),
        }
    }
}

/// Shared requested effort; native support depends on provider and model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// Low effort.
    Low,
    /// Medium effort.
    Medium,
    /// High effort.
    High,
}

impl Effort {
    /// Shared native spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Parse the shared spelling without regard to ASCII case.
    /// Returns an error for an unrecognized value.
    pub fn parse_ignore_case(value: &str) -> Result<Self, String> {
        Self::parse_with_case(value, true)
    }

    fn parse_with_case(value: &str, ignore_case: bool) -> Result<Self, String> {
        [Self::Low, Self::Medium, Self::High]
            .into_iter()
            .find(|p| {
                p.as_str() == value || (ignore_case && p.as_str().eq_ignore_ascii_case(value))
            })
            .ok_or_else(|| format!("invalid effort {value:?}; expected low, medium or high"))
    }
}

impl FromStr for Effort {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse_with_case(value, false)
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parse a positive duration that the current monotonic clock can represent.
/// Returns an error for an invalid, zero or out-of-range duration.
pub fn parse_timeout(value: &str) -> Result<Duration, String> {
    let duration = humantime::parse_duration(value).map_err(|e| e.to_string())?;
    validate_timeout(duration)?;
    Ok(duration)
}

/// Largest prompt, model, or combined native argument payload.
#[cfg(any(feature = "oneshot", feature = "resident"))]
pub(crate) const MAX_INPUT: usize = 1024 * 1024;

#[cfg(any(feature = "oneshot", feature = "resident"))]
const MAX_NATIVE_ARGS: usize = 4096;

#[cfg(any(feature = "oneshot", feature = "resident"))]
pub(crate) fn validate_prompt(prompt: &str) -> Result<(), &'static str> {
    if prompt.trim().is_empty() || prompt.len() > MAX_INPUT {
        return Err("prompt must be nonempty and at most 1 MiB");
    }
    Ok(())
}

#[cfg(any(feature = "oneshot", feature = "resident"))]
pub(crate) fn validate_model(model: Option<&str>) -> Result<(), &'static str> {
    if model.is_some_and(|value| value.trim().is_empty()) {
        return Err("model must not be empty");
    }
    Ok(())
}

#[cfg(any(feature = "oneshot", feature = "resident"))]
pub(crate) fn validate_native_input(
    model: Option<&str>,
    native_args: &[String],
) -> Result<(), &'static str> {
    if native_args.len() > MAX_NATIVE_ARGS
        || model.is_some_and(|value| value.len() > MAX_INPUT)
        || native_args
            .iter()
            .try_fold(0usize, |total, value| total.checked_add(value.len()))
            .is_none_or(|bytes| bytes > MAX_INPUT)
    {
        return Err("native arguments exceed 1 MiB");
    }
    Ok(())
}

/// Largest native session or thread ID accepted for resume or fork.
#[cfg(any(feature = "oneshot", feature = "resident"))]
const MAX_NATIVE_ID: usize = 1024 * 1024;

/// Check a native session or thread ID before it reaches a provider.
///
/// Native CLIs receive the ID as its own argument. Claude declares
/// `--resume [value]` with an optional value and Codex takes the ID as a
/// positional, so an ID that starts with `-` would be parsed as an option.
#[cfg(any(feature = "oneshot", feature = "resident"))]
pub(crate) fn validate_native_id(id: &str) -> Result<(), &'static str> {
    if id.trim().is_empty() {
        return Err("resume ID must not be empty");
    }
    if id.len() > MAX_NATIVE_ID {
        return Err("resume ID exceeds 1 MiB");
    }
    if id.starts_with('-') {
        return Err("resume ID must not start with '-'");
    }
    if id.chars().any(char::is_control) {
        return Err("resume ID must not contain control characters");
    }
    Ok(())
}

pub(crate) fn validate_timeout(duration: Duration) -> Result<(), &'static str> {
    if duration.is_zero() {
        return Err("duration must be greater than zero");
    }
    if Instant::now().checked_add(duration).is_none() {
        return Err("duration exceeds this platform's scheduling range");
    }
    Ok(())
}

#[cfg(all(test, any(feature = "oneshot", feature = "resident")))]
mod tests {
    use super::*;

    #[test]
    fn native_ids_are_bounded_and_cannot_look_like_options() {
        for valid in [
            "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
            "thread name with spaces",
            "fix-\u{e9}t\u{e9}",
            &"a".repeat(MAX_NATIVE_ID),
        ] {
            assert_eq!(validate_native_id(valid), Ok(()), "{:.40}", valid);
        }
        for invalid in [
            "",
            " \t",
            "-c",
            "--dangerously-skip-permissions",
            "native\nid",
            "native\u{7f}id",
            &"a".repeat(MAX_NATIVE_ID + 1),
        ] {
            assert!(validate_native_id(invalid).is_err(), "{:.40}", invalid);
        }
    }
}
