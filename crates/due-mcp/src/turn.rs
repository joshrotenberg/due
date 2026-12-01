use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use due_core::{
    Access, Effort, Provider,
    oneshot::{self, RunOptions},
    result::{ErrorKind, RunError, Status},
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower_mcp::{
    CallToolResult, RequestContext, RequestOutcome, TaskContext, TaskOutcome, Tool, ToolBuilder,
    context::CancellationToken,
};

use super::{
    App, MAX_CONCURRENT_RUNS, invalid_input, provider_schema, resolve_worker_dir, tool_error,
};

const DEFAULT_TIMEOUT_MS: u64 = 1_800_000;
const MAX_TIMEOUT_MS: u64 = 14_400_000;
const WALL_CLOCK_SLACK: Duration = Duration::from_secs(2);
const WALL_CLOCK_POLL: Duration = Duration::from_millis(250);

#[derive(Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
enum AccessMode {
    #[default]
    Read,
    Edit,
    Inherit,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    #[schemars(schema_with = "provider_schema")]
    provider: Provider,
    prompt: String,
    /// Read (default) and edit filter the server environment for secrets.
    /// Edit also allows edits in the working directory. Inherit uses the
    /// provider's permissions and the inherited environment.
    #[serde(default)]
    access: AccessMode,
    model: Option<String>,
    #[serde(default)]
    #[schemars(schema_with = "effort_schema")]
    effort: Option<Effort>,
    /// Defaults to the server's working directory. Relative paths resolve there.
    /// The resolved directory must be the server's working directory or inside it.
    cwd: Option<PathBuf>,
    /// Execution deadline in milliseconds. Defaults to 30 minutes (1800000 ms), capped at 4 hours (14400000 ms).
    #[schemars(range(min = 1))]
    timeout_ms: Option<u64>,
    /// Native session ID to resume.
    resume: Option<String>,
}

fn effort_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"type": "string", "enum": [Effort::Low.as_str(), Effort::Medium.as_str(), Effort::High.as_str()]})
}

pub(super) fn tool(app: Arc<App>) -> Tool {
    let task_app = app.clone();
    ToolBuilder::new("run")
        .description("Run one Claude Code or Codex turn. Defaults to read access. The resolved cwd must be the server's working directory or inside it. To use several worktrees, start the server in a directory that contains them. An attempted run returns its full result, including the applied timeout_ms, and answer text. A capped request also reports timeout_clamped: true. A call rejected before execution returns a typed tool error with no run result, including busy when eight runs are active. Direct calls and MCP tasks default to 30 minutes and cap timeout_ms at 4 hours. A direct run returns no run reference and leaves nothing to release. Pass its session_id as resume on a later run to continue the conversation. In task mode, collect the result later. For multi-turn work that needs follow-ups, live items, or approvals, use spawn followed by wait.")
        .input_schema(serde_json::to_value(schemars::schema_for!(Input)).expect("run schema serializes"))
        .live_task_handler(move |task: TaskContext, args: Value| {
            let app = task_app.clone();
            async move {
                // A completed Task can carry an isError result, including the
                // full RunResult after the provider has settled on cancellation.
                execute(&app, args, task.cancelled(), SystemTime::now)
                    .await
                    .map(TaskOutcome::Completed)
            }
        })
        .fallback_mrtr_handler(move |ctx: RequestContext, args: Value| {
            let app = app.clone();
            async move {
                execute(&app, args, ctx.cancelled(), SystemTime::now)
                    .await
                    .map(RequestOutcome::Complete)
            }
        })
        .build()
}

fn resolve_cwd(root: &Path, cwd: Option<&Path>) -> Result<PathBuf, &'static str> {
    let root = resolve_worker_dir(root)?;
    let Some(cwd) = cwd else {
        return Ok(root);
    };
    let cwd = root
        .join(cwd)
        .canonicalize()
        .ok()
        .filter(|cwd| cwd.is_dir())
        .ok_or("cwd could not be resolved to a directory")?;
    if !cwd.starts_with(&root) {
        return Err("cwd must resolve to the server's working directory or a directory inside it");
    }
    Ok(cwd)
}

fn wall_deadline_reached(
    wall_elapsed: Duration,
    monotonic_elapsed: Duration,
    timeout: Duration,
) -> bool {
    wall_elapsed >= timeout && wall_elapsed.saturating_sub(monotonic_elapsed) > WALL_CLOCK_SLACK
}

async fn wall_deadline(
    wall_start: SystemTime,
    start: Instant,
    timeout: Duration,
    now: &impl Fn() -> SystemTime,
) {
    loop {
        let wall_elapsed = now().duration_since(wall_start).unwrap_or_default();
        if wall_deadline_reached(wall_elapsed, start.elapsed(), timeout) {
            return;
        }
        tokio::time::sleep(WALL_CLOCK_POLL).await;
    }
}

async fn execute(
    app: &App,
    args: Value,
    cancel: impl Future<Output = ()> + Send,
    now: impl Fn() -> SystemTime + Sync,
) -> tower_mcp::Result<CallToolResult> {
    let Ok(_slot) = app.run_slots.try_acquire() else {
        return tool_error(json!({
            "kind": "busy",
            "message": format!("at most {MAX_CONCURRENT_RUNS} one-shot runs can be active")
        }));
    };
    if app.shutdown.is_cancelled() {
        return tool_error(json!({"kind":"cancelled","message":"server shutdown"}));
    }
    let input: Input = match serde_json::from_value(args) {
        Ok(input) => input,
        Err(error) => return invalid_input(&error.to_string()),
    };
    let start = Instant::now();
    let timeout_ms = input
        .timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .min(MAX_TIMEOUT_MS);
    let timeout = Duration::from_millis(timeout_ms);
    let wall_start = now();
    let cwd = match resolve_cwd(&app.config.cwd, input.cwd.as_deref()) {
        Ok(cwd) => cwd,
        Err(message) => return invalid_input(message),
    };
    let mut options = RunOptions::new(input.provider);
    options.access = match input.access {
        AccessMode::Read => Some(Access::Read),
        AccessMode::Edit => Some(Access::Edit),
        AccessMode::Inherit => None,
    };
    options
        .managed_settings
        .clone_from(&app.config.managed_settings);
    options.model = input.model;
    options.effort = input.effort;
    options.cwd = Some(cwd);
    options.timeout = Some(timeout);
    options.resume = input.resume;
    options.binary = app.config.binary(input.provider);
    let mut wall_expired = false;
    let mut result = {
        let wall_stop = CancellationToken::new();
        let run = oneshot::execute(&options, &input.prompt, Arc::new(()), async {
            tokio::select! {
                biased;
                () = cancel => {},
                () = app.shutdown.cancelled() => {},
                () = wall_stop.cancelled() => wall_expired = true,
            }
        });
        tokio::pin!(run);
        tokio::select! {
            biased;
            // On wake, collect an already completed turn before checking the clock.
            result = &mut run => result,
            () = wall_deadline(wall_start, start, timeout, &now) => {
                wall_stop.cancel();
                run.await
            }
        }
    };
    if let Some(error) = &result.error
        && error.kind == ErrorKind::WorkerDepthLimit
    {
        return tool_error(json!({"kind": error.kind, "message": error.message}));
    }
    if let Some(error) = &result.error
        && error.kind == ErrorKind::InvalidInput
    {
        return invalid_input(
            &error
                .message
                .replace("--cwd", "cwd")
                .replace("--access", "access"),
        );
    }
    // Only relabel a cancellation that the wall-clock backup actually triggered.
    if wall_expired && matches!(result.status, Status::Cancelled) {
        result = result.fail(RunError::new(
            ErrorKind::Timeout,
            format!("run exceeded its wall-clock deadline ({timeout_ms} ms)"),
        ));
    }
    result.duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

    let mut value = serde_json::to_value(&result)?;
    value["timeout_ms"] = timeout_ms.into();
    if input
        .timeout_ms
        .is_some_and(|requested| requested > MAX_TIMEOUT_MS)
    {
        value["timeout_clamped"] = true.into();
    }
    let mut response = CallToolResult::text(result.text);
    response.structured_content = Some(value);
    response.is_error = !matches!(result.status, Status::Succeeded);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_backup_requires_an_expired_budget_and_more_than_two_seconds_of_clock_drift() {
        let timeout = Duration::from_secs(10);
        for (wall_ms, monotonic_ms, expired) in [
            (9_999, 1_000, false),
            (10_000, 8_000, false),
            (10_000, 7_999, true),
            (20_000, 20_000, false),
            (10_000, 20_000, false),
        ] {
            assert_eq!(
                wall_deadline_reached(
                    Duration::from_millis(wall_ms),
                    Duration::from_millis(monotonic_ms),
                    timeout
                ),
                expired
            );
        }
    }

    #[cfg(unix)]
    fn fake_app(root: &Path, mode: &str) -> Arc<App> {
        use std::{fs, os::unix::fs::PermissionsExt};

        fs::write(
            root.join("fake-agent.sh"),
            include_bytes!("../../due-cli/tests/fixtures/fake-agent.sh"),
        )
        .unwrap();
        let provider = root.join("provider");
        fs::write(&provider, format!("#!/bin/sh\nDUE_TEST_PROVIDER=codex DUE_TEST_MODE={mode} DUE_TEST_DIR=. exec /bin/sh ./fake-agent.sh \"$@\"\n")).unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = crate::Config::new(root);
        config.codex_binary = Some(provider);
        crate::connection(config).unwrap().0
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn completion_before_the_wall_check_keeps_the_successful_result() {
        if !crate::test_support::in_temp_home() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let app = fake_app(dir.path(), "success");
        // The provider drops the cancellation future when it settles. Simulate
        // sleep between that completion and the MCP result being serialized.
        let (settled, cancel) = tokio::sync::oneshot::channel::<()>();
        let now = || {
            if settled.is_closed() {
                SystemTime::UNIX_EPOCH + Duration::from_secs(3600)
            } else {
                SystemTime::UNIX_EPOCH
            }
        };
        let response = execute(
            &app,
            json!({"provider":"codex","prompt":"Finish."}),
            async {
                let _ = cancel.await;
            },
            now,
        )
        .await
        .unwrap();
        assert!(settled.is_closed());
        assert!(!response.is_error);
        let result = response.structured_content.unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["text"], "FINAL ANSWER");
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn sleep_during_a_run_expires_the_default_wall_deadline() {
        if !crate::test_support::in_temp_home() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // The override is process-wide. This test runs in an isolated test process.
        due_core::oneshot::set_test_stop_grace(crate::fixture_cleanup::INTERRUPT_GRACE);
        let app = fake_app(root, "interruptible");
        let ready = root.join("pids");
        let now = || {
            if ready.exists() {
                SystemTime::UNIX_EPOCH + Duration::from_millis(DEFAULT_TIMEOUT_MS)
            } else {
                SystemTime::UNIX_EPOCH
            }
        };
        let started = tokio::time::Instant::now();
        let (response, ()) = tokio::join!(
            execute(
                &app,
                json!({"provider":"codex","prompt":"Wait."}),
                std::future::pending(),
                now
            ),
            async {
                // Keep Tokio time paused until the native fixture is ready.
                let start = Instant::now();
                while !ready.exists() {
                    assert!(
                        start.elapsed() < Duration::from_secs(10),
                        "fixture did not start"
                    );
                    tokio::task::yield_now().await;
                }
                tokio::time::advance(WALL_CLOCK_POLL).await;
                // Let the real subprocess receive SIGINT and reap its child
                // before the wrapper's termination grace period expires.
                tokio::time::resume();
            }
        );
        assert!(started.elapsed() < Duration::from_millis(DEFAULT_TIMEOUT_MS));
        let response = response.unwrap();
        assert!(response.is_error);
        let result = response.structured_content.unwrap();
        assert_eq!(result["status"], "timed_out");
        assert_eq!(result["error"]["kind"], "timeout");
        assert_eq!(
            result["error"]["message"],
            format!("run exceeded its wall-clock deadline ({DEFAULT_TIMEOUT_MS} ms)")
        );
        assert_eq!(result["timeout_ms"], DEFAULT_TIMEOUT_MS);
        crate::fixture_cleanup::assert_stopped(root);
    }

    #[test]
    fn clients_cannot_request_environment_pass_through() {
        let result = serde_json::from_value::<Input>(json!({
            "provider": "codex", "prompt": "Review this.", "access": "read", "env": ["GITHUB_TOKEN"]
        }));
        assert!(result.is_err());
    }
}
