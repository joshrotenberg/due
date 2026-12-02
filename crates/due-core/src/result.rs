//! Outcomes and metadata for native provider turns.

use std::{
    fmt, io,
    path::{Path, PathBuf},
};

use serde::{Serialize, Serializer, ser::SerializeStruct};

use crate::types::{Access, Effort, EnvMode, Provider};

/// Completion status of a turn or dry run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Status {
    /// The provider completed the turn successfully.
    Succeeded,
    /// Intake or execution failed.
    Failed,
    /// The execution budget expired.
    TimedOut,
    /// The caller cancelled the run.
    Cancelled,
    /// A dry run resolved an invocation without launching the provider.
    Planned,
}

/// Outcome of one turn, including partial output when available.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RunResult {
    /// Version of the serialized run result.
    pub schema_version: u32,
    /// For `due run`, present when tracing was initialized. Resident turn results
    /// use the Due turn ID, independently of tracing.
    /// The `oneshot::execute` library path leaves this unset.
    pub run_id: Option<String>,
    /// Caller-supplied label set by the `due run` CLI.
    pub correlation_id: Option<String>,
    /// Trace delivery summary, when tracing was enabled.
    pub trace: Option<TraceSummary>,
    /// Observed process leftovers from a one-shot run that launched a provider.
    pub cleanup: Option<Cleanup>,
    /// Tool permission denials reported by the provider.
    pub permission_denials: PermissionDenials,
    /// Null only when a JSON request was rejected before resolving an invocation.
    pub provider: Option<Provider>,
    /// Settings requested by the caller and reported by the provider.
    pub provenance: Provenance,
    /// How the run ended.
    pub status: Status,
    /// The final answer or the available partial assistant text.
    pub text: String,
    /// Native structured data, or a decoded final answer requested with --schema.
    pub structured_output: Option<serde_json::Value>,
    /// Due does not independently validate answers against the requested schema.
    pub answer_schema_validation: AnswerSchemaValidation,
    /// Native conversation identifier, when observed.
    pub session_id: Option<String>,
    /// Local resume preflight outcome, if one was recorded.
    pub resume_check: Option<ResumeCheckResult>,
    /// Provider token counts, when reported.
    pub usage: Option<Usage>,
    /// Provider-reported cost in US dollars.
    pub cost_usd: Option<f64>,
    /// Run duration in milliseconds.
    pub duration_ms: u64,
    /// The run failure, when present.
    pub error: Option<RunError>,
    /// Resolved command for a dry run.
    pub invocation: Option<Invocation>,
    /// Due access policy selected for the resolved run.
    pub access: Option<Access>,
    /// Whether the resolved run opted in to provider networking.
    pub net: bool,
    /// Provider-specific limits of the selected network policy, when applicable.
    pub net_note: Option<&'static str>,
    /// Environment changes recorded for the provider launch.
    pub env: Option<InvocationEnv>,
    /// Claude settings files considered for deny rule carryover.
    pub deny_files: Vec<DenyFile>,
    /// Bounded execution diagnostics.
    pub diagnostics: String,
}

/// Process observations after the one-shot wrapper settled.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct Cleanup {
    /// Whether any tracked process survived or a listing failed.
    pub state: CleanupState,
    /// Number of distinct process identities tracked, up to 4096.
    pub tracked: usize,
    /// Whether the tracking or process listing limit was reached.
    pub tracking_truncated: bool,
    /// Up to 32 observed or suspected survivors.
    pub leftovers: Vec<LeftoverProcess>,
    /// Whether more surviving tracked processes were found.
    pub leftovers_truncated: bool,
}

/// Outcome of one-shot process observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CleanupState {
    /// No tracked survivor was observed.
    Clean,
    /// At least one tracked survivor was observed or suspected.
    Leftovers,
    /// Process observation was unavailable, failed, or timed out.
    Unavailable,
}

/// A process that survived or may have survived wrapper settlement.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct LeftoverProcess {
    /// Process ID checked during final observation.
    pub pid: u32,
    /// Process group ID in the final listing, or the last observed group if unverified.
    pub pgid: u32,
    /// Short kernel process name without arguments, when identity was verified.
    pub name: Option<String>,
    /// Whether Due confirmed the process was alive with the same start time.
    pub verified: bool,
}

/// This describes Due's independent validation, not a provider's enforcement.
#[derive(Debug, Default, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AnswerSchemaValidation {
    /// Intake failed before common schema intent could be resolved.
    #[serde(rename = "not_resolved")]
    Unresolved,
    /// The caller did not request an answer schema.
    #[default]
    NotRequested,
    /// The caller requested a schema and Due did not independently validate the answer.
    NotPerformed,
}

/// Resolved caller intent is independent of evidence from native turn metadata.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct Provenance {
    /// None means intake failed before the merged request was resolved.
    pub requested: Option<RequestedSettings>,
    /// Evidence from provider output.
    pub reported: ReportedSettings,
    /// Model and effort the provider recorded as its configuration for the turn.
    pub configured: ConfiguredSettings,
    /// Version of the provider CLI.
    pub cli: CliProvenance,
}

/// Where the provider CLI version was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CliSource {
    /// Claude's root `system` `init` record.
    ClaudeInit,
    /// The one-shot Codex executable's `--version` output.
    CodexVersion,
    /// The resident Codex app server's `initialize` response user agent.
    CodexUserAgent,
}

/// Provider CLI version evidence. Both fields are empty without a usable version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CliProvenance {
    /// Provider CLI version, at most 64 bytes of printable ASCII.
    pub version: Option<String>,
    /// Source of the version.
    pub source: Option<CliSource>,
}

impl CliProvenance {
    pub(crate) fn new(source: CliSource, version: &str) -> Self {
        if version.len() <= 64
            && !version.trim().is_empty()
            && version.bytes().all(|byte| (b' '..=b'~').contains(&byte))
        {
            Self {
                version: Some(version.to_owned()),
                source: Some(source),
            }
        } else {
            Self::default()
        }
    }
}

/// The longest model or effort name a result retains, in bytes.
const MAX_NAME: usize = 256;

/// A nonblank name without control characters, within [`MAX_NAME`] bytes.
fn bounded_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control) && name.len() <= MAX_NAME
}

/// Where configured settings were read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConfiguredSource {
    /// The first `turn_context` record in the rollout after the run began,
    /// read only when the run's turn started.
    CodexTurnContext,
    /// The `thread/start`, `thread/resume` or `thread/fork` response, with the
    /// effort of an accepted `turn/start` replacing the thread's.
    CodexThread,
    /// Claude's `system` `init` record.
    ClaudeInit,
}

/// Provider configuration for a turn, as opposed to per-message evidence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ConfiguredSettings {
    /// Native model name from the provider's configuration record.
    pub model: Option<String>,
    /// Native effort name from the provider's configuration record.
    pub effort: Option<String>,
    /// Record the values came from. None when neither value was available.
    pub source: Option<ConfiguredSource>,
}

impl ConfiguredSettings {
    /// Keep the names that are nonblank, free of control characters and at most
    /// 256 bytes. Without either name, every field is empty.
    pub fn new(source: ConfiguredSource, model: Option<&str>, effort: Option<&str>) -> Self {
        let keep = |name: Option<&str>| name.filter(|name| bounded_name(name)).map(str::to_owned);
        let (model, effort) = (keep(model), keep(effort));
        let source = (model.is_some() || effort.is_some()).then_some(source);
        Self {
            model,
            effort,
            source,
        }
    }

    /// No configuration was recorded.
    pub fn is_empty(&self) -> bool {
        self.source.is_none()
    }
}

/// Provider settings requested for a turn.
#[derive(Debug, Default, Clone, Serialize)]
#[non_exhaustive]
pub struct RequestedSettings {
    /// Explicit model name or alias, if supplied.
    pub model: Option<String>,
    /// Shared spelling of the explicitly requested effort.
    pub effort: Option<&'static str>,
}

impl RequestedSettings {
    /// Capture an optional model and effort in their result representation.
    pub fn new(model: Option<&str>, effort: Option<Effort>) -> Self {
        Self {
            model: model.map(str::to_owned),
            effort: effort.map(Effort::as_str),
        }
    }
}

/// Settings observed in the provider's turn output.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct ReportedSettings {
    /// Unique native model IDs, in observation order, never requested aliases.
    pub models: Vec<String>,
    /// Neither pinned native turn surface currently reports actual effort.
    pub effort: Option<String>,
    /// At least one model ID exceeded the count or byte bound.
    pub truncated: bool,
}

impl ReportedSettings {
    /// Record a new model ID, ignoring duplicates and malformed IDs.
    /// Sets `truncated` if the byte or count limit is exceeded.
    pub fn model(&mut self, model: &str) {
        if model.trim().is_empty() || model.chars().any(char::is_control) {
            return;
        }
        if self.models.iter().any(|known| known == model) {
            return;
        }
        // Do not truncate an ID into a different, apparently valid model name.
        if model.len() > MAX_NAME || self.models.len() == 16 {
            self.truncated = true;
            return;
        }
        self.models.push(model.to_owned());
    }

    /// Append the other observation's model IDs under the same limits and retain truncation.
    pub fn merge(&mut self, other: Self) {
        for model in other.models {
            self.model(&model);
        }
        self.truncated |= other.truncated;
    }
}

/// Bounded metadata from Claude's native terminal records.
#[derive(Debug, Default, Clone, Serialize)]
#[non_exhaustive]
pub struct PermissionDenials {
    /// Denials retained from the native output.
    pub items: Vec<PermissionDenial>,
    /// Some native records could not be retained or decoded.
    pub incomplete: bool,
}

/// A native tool use that was denied permission.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct PermissionDenial {
    /// Tool name in the native output.
    pub tool_name: String,
    /// Native identifier of the denied tool use.
    pub tool_use_id: String,
}

impl Serialize for RunResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let has_denials =
            !self.permission_denials.items.is_empty() || self.permission_denials.incomplete;
        let count = 14
            + usize::from(has_denials)
            + usize::from(self.run_id.is_some())
            + usize::from(self.correlation_id.is_some())
            + usize::from(self.trace.is_some())
            + usize::from(self.cleanup.is_some())
            + usize::from(self.resume_check.is_some())
            + usize::from(self.invocation.is_some())
            + usize::from(self.access.is_some())
            + usize::from(self.net_note.is_some())
            + usize::from(self.env.is_some())
            + usize::from(!self.deny_files.is_empty());
        let mut fields = serializer.serialize_struct("RunResult", count)?;
        fields.serialize_field("schema_version", &self.schema_version)?;
        if let Some(run_id) = &self.run_id {
            fields.serialize_field("run_id", run_id)?;
        }
        if let Some(correlation_id) = &self.correlation_id {
            fields.serialize_field("correlation_id", correlation_id)?;
        }
        if let Some(trace) = &self.trace {
            fields.serialize_field("trace", trace)?;
        }
        if let Some(cleanup) = &self.cleanup {
            fields.serialize_field("cleanup", cleanup)?;
        }
        if has_denials {
            fields.serialize_field("permission_denials", &self.permission_denials)?;
        }
        fields.serialize_field("provider", &self.provider)?;
        fields.serialize_field("provenance", &self.provenance)?;
        fields.serialize_field("status", &self.status)?;
        fields.serialize_field("text", &self.text)?;
        fields.serialize_field("structured_output", &self.structured_output)?;
        // Compute presence at serialization time so Some(Null) cannot be confused
        // with None, and provider adapters cannot leave a separate flag stale.
        fields.serialize_field(
            "structured_output_present",
            &self.structured_output.is_some(),
        )?;
        fields.serialize_field("answer_schema_validation", &self.answer_schema_validation)?;
        fields.serialize_field("session_id", &self.session_id)?;
        if let Some(resume_check) = &self.resume_check {
            fields.serialize_field("resume_check", resume_check)?;
        }
        fields.serialize_field("usage", &self.usage)?;
        fields.serialize_field("cost_usd", &self.cost_usd)?;
        fields.serialize_field("duration_ms", &self.duration_ms)?;
        fields.serialize_field("error", &self.error)?;
        if let Some(invocation) = &self.invocation {
            fields.serialize_field("invocation", invocation)?;
        }
        fields.serialize_field("access", Access::selection(self.access))?;
        if self.access.is_some() {
            fields.serialize_field("net", &self.net)?;
        }
        if let Some(note) = self.net_note {
            fields.serialize_field("net_note", note)?;
        }
        if let Some(env) = &self.env {
            fields.serialize_field("env", env)?;
        }
        if !self.deny_files.is_empty() {
            fields.serialize_field("deny_files", &self.deny_files)?;
        }
        fields.end()
    }
}

/// The local session check for a one-shot resume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ResumeCheckResult {
    /// The session can accept a headless turn.
    Clear,
    /// Local state indicates the session is in use.
    Refused {
        /// Machine-readable refusal reason.
        reason: &'static str,
        /// Observed session state.
        state: &'static str,
        /// Kind of process or client holding the session, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        holder: Option<String>,
    },
    /// The session could not be uniquely located in local history.
    NotFound,
    /// The local check could not determine the session's state.
    Unavailable {
        /// Diagnostic from the failed state check.
        detail: String,
    },
    /// The caller opted out of the check.
    Skipped,
}

/// Delivery summary for a run's trace sink.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct TraceSummary {
    /// Trace delivery was incomplete or could not be confirmed.
    pub incomplete: bool,
    /// Number of trace records dropped.
    pub dropped_records: u64,
}

impl TraceSummary {
    /// Record whether all trace records were delivered and how many were dropped.
    pub fn new(incomplete: bool, dropped_records: u64) -> Self {
        Self {
            incomplete,
            dropped_records,
        }
    }
}

/// Token counts reported by the provider for a turn.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct Usage {
    /// Native input counter; cache inclusion differs between providers.
    pub input_tokens: Option<u64>,
    /// Input tokens read from cache.
    pub cached_input_tokens: Option<u64>,
    /// Input tokens written to cache.
    pub cache_write_input_tokens: Option<u64>,
    /// Native output token count.
    pub output_tokens: Option<u64>,
    /// Tokens the provider attributed to reasoning.
    pub reasoning_output_tokens: Option<u64>,
    /// Only the provider's explicit total; do not guess overlapping bucket totals.
    pub total_tokens: Option<u64>,
}

/// A settings file inspected for a Claude access policy.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DenyFile {
    /// A checked settings file contributed this many deny entries.
    Applied {
        /// Source of the rules.
        #[serde(serialize_with = "serialize_path_lossy")]
        path: PathBuf,
        /// Number of deny entries in the file.
        count: usize,
    },
    /// Due skipped the file before reading it.
    Skipped {
        /// Settings file that was skipped.
        #[serde(serialize_with = "serialize_path_lossy")]
        path: PathBuf,
        /// Reason the guard rejected the file.
        reason: DenySkipReason,
    },
}

impl fmt::Display for DenyFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied { path, count } => write!(f, "deny rules from {path:?}: {count}"),
            Self::Skipped { path, reason } => {
                write!(f, "skipped deny rules from {path:?}: {reason}")
            }
        }
    }
}

/// Why Due skipped a Claude settings source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DenySkipReason {
    /// The file or settings directory is a symbolic link.
    Symlink,
    /// The owner is outside the trusted identities for this source.
    ForeignOwner,
    /// Group or other users can write administrator policy.
    GroupOrWorldWritable,
}

impl fmt::Display for DenySkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Symlink => "symlink",
            Self::ForeignOwner => "foreign_owner",
            Self::GroupOrWorldWritable => "group_or_world_writable",
        })
    }
}

/// Environment changes for a provider launch.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct InvocationEnv {
    /// Policy used for a one-shot run under an access mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<EnvMode>,
    /// Variables set for the child and their values.
    pub set: std::collections::BTreeMap<String, String>,
    /// Variables removed from the child's environment.
    pub removed: Vec<String>,
    /// Caller variables passed through by explicit request.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub passed: Vec<String>,
    /// Requested names absent from the caller's environment.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_set: Vec<String>,
    /// Removed credential variables for enabled Claude cloud sign-in paths.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cloud_auth: Vec<CloudAuthHint>,
}

/// A cloud sign-in switch and the names of credentials to pass explicitly.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct CloudAuthHint {
    /// The enabled provider routing switch.
    pub switch: &'static str,
    /// Removed variable names that the sign-in path can use.
    pub pass: Vec<String>,
}

/// Resolved provider command reported by a dry run.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct Invocation {
    /// Name of the CLI request profile used to prepare this plan, if selected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Executable to launch.
    #[serde(serialize_with = "serialize_path_lossy")]
    pub binary: PathBuf,
    /// Resolved working directory.
    #[serde(serialize_with = "serialize_path_lossy")]
    pub cwd: PathBuf,
    /// Arguments passed after the executable name.
    pub args: Vec<String>,
    /// Prompt size on standard input in bytes.
    pub stdin_bytes: usize,
    /// Size of the CLI request instructions, excluding the separator.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_bytes: Option<usize>,
    /// Changes relative to the inherited environment, if recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<InvocationEnv>,
}

fn serialize_path_lossy<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

impl Invocation {
    /// Describe the command and its input size, with no environment changes.
    pub fn new(binary: PathBuf, cwd: PathBuf, args: Vec<String>, stdin_bytes: usize) -> Self {
        Self {
            profile: None,
            binary,
            cwd,
            args,
            stdin_bytes,
            instructions_bytes: None,
            env: None,
        }
    }
}

/// Machine-readable categories of failures recorded in a run result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    /// The supplied input or options were invalid.
    InvalidInput,
    /// Starting a worker would exceed DUE_MAX_WORKER_DEPTH.
    WorkerDepthLimit,
    /// The provider could not authenticate.
    Authentication,
    /// The provider's turn limit was reached.
    MaxTurns,
    /// The provider's cost limit was reached.
    MaxBudget,
    /// The provider could not use its configuration.
    Configuration,
    /// The provider could not find the requested session.
    SessionNotFound,
    /// The local resume preflight refused a session in use.
    SessionBusy,
    /// A required local resume check could not verify that the session was clear.
    ResumeUnverified,
    /// The selected provider or execution mode lacks a requested capability.
    Unsupported,
    /// The provider reported an execution failure without a more specific category.
    Provider,
    /// The provider output did not meet the expected protocol.
    Protocol,
    /// An operation on a file or process failed.
    Io,
    /// The run exceeded its time budget.
    Timeout,
    /// The run was stopped on request.
    Cancelled,
    /// The provider executable could not be found.
    NotFound,
}

/// A failed turn or rejected invocation, with a category and diagnostic.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct RunError {
    /// Machine-readable failure category.
    pub kind: ErrorKind,
    /// Human-readable diagnostic.
    pub message: String,
    /// Native exit status code, when reported.
    pub provider_exit_code: Option<i32>,
}

impl fmt::Display for RunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RunError {}

impl RunError {
    /// Create a failure without a native exit status.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            provider_exit_code: None,
        }
    }

    /// Create an invalid-input failure with the supplied diagnostic.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidInput, message)
    }

    /// Create a failure for missing or invalid provider protocol data.
    pub fn protocol(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Protocol, message)
    }

    /// Create an I/O failure whose message includes the operation and error.
    pub fn io(context: &str, error: io::Error) -> Self {
        Self::new(ErrorKind::Io, format!("{context}: {error}"))
    }

    /// Attach the observed native exit status to this failure.
    pub fn with_exit_code(mut self, code: i32) -> Self {
        self.provider_exit_code = Some(code);
        self
    }

    /// Return the Due CLI process exit code for this failure category.
    pub fn exit_code(&self) -> u8 {
        match self.kind {
            ErrorKind::InvalidInput => 2,
            ErrorKind::SessionBusy | ErrorKind::ResumeUnverified => 3,
            ErrorKind::Timeout => 124,
            ErrorKind::Cancelled => 130,
            ErrorKind::NotFound => 127,
            _ => 1,
        }
    }
}

impl RunResult {
    /// Create an empty successful result for the selected provider.
    pub fn new(provider: Provider) -> Self {
        Self::empty(Some(provider))
    }

    /// Build the result of a request rejected before provider and schema resolution.
    pub fn rejected(error: RunError) -> Self {
        Self {
            answer_schema_validation: AnswerSchemaValidation::Unresolved,
            ..Self::empty(None)
        }
        .fail(error)
    }

    fn empty(provider: Option<Provider>) -> Self {
        Self {
            schema_version: 1,
            run_id: None,
            correlation_id: None,
            trace: None,
            cleanup: None,
            permission_denials: PermissionDenials::default(),
            provider,
            provenance: Provenance {
                requested: provider.map(|_| RequestedSettings::default()),
                ..Provenance::default()
            },
            status: Status::Succeeded,
            text: String::new(),
            structured_output: None,
            answer_schema_validation: AnswerSchemaValidation::NotRequested,
            session_id: None,
            resume_check: None,
            usage: None,
            cost_usd: None,
            duration_ms: 0,
            error: None,
            invocation: None,
            access: None,
            net: false,
            net_note: None,
            env: None,
            deny_files: Vec::new(),
            diagnostics: String::new(),
        }
    }

    /// Record whether the caller requested an answer schema.
    pub fn with_schema_requested(mut self, requested: bool) -> Self {
        self.answer_schema_validation = if requested {
            AnswerSchemaValidation::NotPerformed
        } else {
            AnswerSchemaValidation::NotRequested
        };
        self
    }

    /// Record the model and effort requested by the caller.
    pub fn with_requested(mut self, model: Option<&str>, effort: Option<Effort>) -> Self {
        self.provenance.requested = Some(RequestedSettings::new(model, effort));
        self
    }

    /// Record a bounded diagnostic and set the status from the failure category.
    pub fn fail(mut self, error: RunError) -> Self {
        let mut error = error;
        error.message = crate::diagnostics::diagnostic(&error.message);
        self.status = match error.kind {
            ErrorKind::Timeout => Status::TimedOut,
            ErrorKind::Cancelled => Status::Cancelled,
            _ => Status::Failed,
        };
        self.error = Some(error);
        self
    }

    /// Build a dry-run result containing the resolved invocation.
    pub fn planned(provider: Provider, invocation: Invocation) -> Self {
        Self {
            status: Status::Planned,
            invocation: Some(invocation),
            ..Self::new(provider)
        }
    }

    /// Return the Due CLI exit code, or zero if no failure was recorded.
    pub fn exit_code(&self) -> u8 {
        self.error.as_ref().map_or(0, RunError::exit_code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[cfg(unix)]
    #[test]
    fn non_utf8_result_paths_serialize_lossily() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let path = PathBuf::from(OsStr::from_bytes(b"/test/\xff"));
        let mut result = RunResult::new(Provider::Claude);
        result.invocation = Some(Invocation::new(path.clone(), path.clone(), vec![], 0));
        result.deny_files = vec![
            DenyFile::Applied {
                path: path.clone(),
                count: 1,
            },
            DenyFile::Skipped {
                path,
                reason: DenySkipReason::Symlink,
            },
        ];
        let bytes = serde_json::to_vec(&result).unwrap();
        let encoded: Value = serde_json::from_slice(&bytes).unwrap();
        for key in ["binary", "cwd"] {
            assert_eq!(encoded["invocation"][key], "/test/\u{fffd}");
        }
        for file in encoded["deny_files"].as_array().unwrap() {
            assert_eq!(file["path"], "/test/\u{fffd}");
        }
    }

    #[test]
    fn output_presence_is_computed_without_losing_explicit_null() {
        let mut result = RunResult::new(Provider::Claude);
        for (output, present) in [
            (None, false),
            (Some(Value::Null), true),
            (Some(json!({})), true),
            (None, false),
        ] {
            result.structured_output = output.clone();
            let encoded = serde_json::to_value(&result).unwrap();
            assert_eq!(encoded["structured_output_present"], present);
            assert_eq!(encoded["structured_output"], output.unwrap_or(Value::Null));
        }
    }
}
