use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use due_core::{
    Access, Effort, Provider,
    oneshot::{self, RunOptions},
    result::{ErrorKind, Status},
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower_mcp::{
    CallToolResult, RequestContext, RequestOutcome, TaskContext, TaskOutcome, Tool, ToolBuilder,
};

use super::{App, MAX_CONCURRENT_RUNS, invalid_input, provider_schema, tool_error};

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
    /// Provider execution deadline in milliseconds.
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
        .description("Run one Claude Code or Codex turn. Defaults to read access. The resolved cwd must be the server's working directory or inside it. To use several worktrees, start the server in a directory that contains them. An attempted run returns its full result and answer text. A call rejected before execution returns a typed tool error with no run result, including busy when eight runs are active. Call directly to wait for the result, or request an MCP task to collect it later. Use spawn for a worker that needs follow-ups, live items, or permission replies.")
        .input_schema(serde_json::to_value(schemars::schema_for!(Input)).expect("run schema serializes"))
        .live_task_handler(move |task: TaskContext, args: Value| {
            let app = task_app.clone();
            async move {
                // A completed Task can carry an isError result, including the
                // full RunResult after the provider has settled on cancellation.
                execute(&app, args, task.cancelled())
                    .await
                    .map(TaskOutcome::Completed)
            }
        })
        .fallback_mrtr_handler(move |ctx: RequestContext, args: Value| {
            let app = app.clone();
            async move {
                execute(&app, args, ctx.cancelled())
                    .await
                    .map(RequestOutcome::Complete)
            }
        })
        .build()
}

fn resolve_cwd(root: &Path, cwd: Option<&Path>) -> Result<PathBuf, &'static str> {
    let root = root
        .canonicalize()
        .ok()
        .filter(|root| root.is_dir())
        .ok_or("the server's working directory could not be resolved to a directory")?;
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

async fn execute(
    app: &App,
    args: Value,
    cancel: impl Future<Output = ()> + Send,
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
    options.model = input.model;
    options.effort = input.effort;
    options.cwd = Some(cwd);
    options.timeout = input.timeout_ms.map(Duration::from_millis);
    options.resume = input.resume;
    options.binary = app.config.binary(input.provider);
    let mut result = oneshot::execute(&options, &input.prompt, Arc::new(()), async {
        tokio::select! {
            () = cancel => {}
            () = app.shutdown.cancelled() => {}
        }
    })
    .await;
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
    result.duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

    let value = serde_json::to_value(&result)?;
    let mut response = CallToolResult::text(result.text);
    response.structured_content = Some(value);
    response.is_error = !matches!(result.status, Status::Succeeded);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_cannot_request_environment_pass_through() {
        let result = serde_json::from_value::<Input>(json!({
            "provider": "codex", "prompt": "Review this.", "access": "read", "env": ["GITHUB_TOKEN"]
        }));
        assert!(result.is_err());
    }
}
