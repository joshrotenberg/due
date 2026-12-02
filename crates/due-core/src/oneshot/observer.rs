use serde::Serialize;

use crate::result::{Cleanup, InvocationEnv};

/// Categories describe observed native activity, not equal units of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActivityKind {
    /// A native command execution.
    Command,
    /// A file edit or other change to the workspace.
    FileChange,
    /// A call to an MCP tool.
    McpCall,
    /// A provider web search.
    WebSearch,
    /// A change to the provider's plan.
    PlanUpdate,
    /// A provider status notification.
    StatusUpdate,
    /// A tool call with no more specific activity category.
    ToolCall,
    /// A native item whose category could not be determined.
    Unknown,
}

/// Status reported when a native activity completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActivityStatus {
    /// The activity completed successfully.
    Succeeded,
    /// The activity reported a failure.
    Failed,
    /// The activity was stopped.
    Cancelled,
    /// The provider did not report a recognized outcome.
    Unknown,
}

/// Receives native execution progress on the caller's behalf.
pub trait RunObserver: Send + Sync + 'static {
    /// Select streaming execution when true.
    fn enabled(&self) -> bool {
        true
    }
    /// Opt into provider-derived activity and message labels.
    fn detail_enabled(&self) -> bool {
        false
    }
    /// Reports environment changes ahead of launch, including during buffered execution.
    fn environment(&self, _env: &InvocationEnv) {}
    /// Reports Claude settings files after resolving the policy for a real run.
    fn deny_files(&self, _files: &[crate::result::DenyFile]) {}
    /// Reports the network opt-in ahead of launch, including during buffered execution.
    fn network_enabled(&self) {}
    /// Reports the child PID and its process group, when available.
    fn spawned(&self, _pid: u32, _pgid: Option<u32>) {}
    /// Reports process observations after the one-shot wrapper settles.
    fn cleanup(&self, _cleanup: &Cleanup) {}
    /// Reports a native session ID observed during the run.
    fn session(&self, _id: &str) {}
    /// Reports a lifecycle event identified by a static label.
    fn phase(&self, _event: &'static str) {}
    /// Reports assistant text by byte count, with optional message detail.
    fn assistant(&self, _bytes: usize, _detail: Option<&str>) {}
    /// Reports a newly observed activity with any known ID, tool and detail.
    fn activity_started(
        &self,
        _id: Option<&str>,
        _kind: ActivityKind,
        _tool: Option<&str>,
        _detail: Option<&str>,
    ) {
    }
    /// Reports a completed activity and its observed status.
    fn activity_completed(
        &self,
        _id: Option<&str>,
        _kind: ActivityKind,
        _status: ActivityStatus,
        _tool: Option<&str>,
        _detail: Option<&str>,
    ) {
    }
    /// Reports additional detail for an observed activity.
    fn activity_detail(
        &self,
        _id: Option<&str>,
        _kind: ActivityKind,
        _tool: Option<&str>,
        _detail: &str,
    ) {
    }
    /// Reports a native Claude Bash denial's input, which can reflect a hook rewrite.
    /// Delivered only when `detail_enabled` is true.
    fn permission_check_input(&self, _tool_use_id: &str, _command: &str) {}
}

/// Use the buffered path without callbacks.
impl RunObserver for () {
    fn enabled(&self) -> bool {
        false
    }
}
