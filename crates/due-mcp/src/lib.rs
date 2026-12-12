//! Host Due workers over one MCP connection using newline-delimited I/O.

mod profiles;
mod sessions;
mod turn;

#[cfg(all(test, unix))]
#[path = "../tests/support/mod.rs"]
mod test_support;

#[cfg(all(test, unix))]
#[path = "../../due-cli/tests/fixtures/assert_stopped.rs"]
mod fixture_cleanup;

use std::{
    collections::BTreeMap,
    env,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub use profiles::ProfileCatalog;

use due_core::{
    Access, Assignment, Engine, FollowUp, InteractionRef, Limits, Provider, RunRef, SessionRef,
    WaitOptions, WaitUntil, WorkerOptions,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::Semaphore,
};
use tower_mcp::{
    BoxError, CallToolResult, LiveTaskExecutionHandle, McpRouter, ProtocolSupport, StdioPipes,
    StdioTransport, ToolBuilder,
    context::CancellationToken,
    extract::{Context, Json, State},
};

const MAX_CONCURRENT_REQUESTS: usize = 16;
const MAX_CONCURRENT_RUNS: u32 = 8;
const MAX_SESSION_QUERIES: usize = 4;
// Preserve time to drain the transport after the provider's stop grace.
fn drain_timeout() -> Duration {
    due_core::oneshot::stop_grace() + Duration::from_secs(3)
}

/// Host-controlled settings for one MCP connection.
pub struct Config {
    /// Working directory for workers and the default and boundary for one-shot runs.
    pub cwd: PathBuf,
    /// Host-selected Claude managed settings for workers using Due's access policy.
    pub managed_settings: Option<PathBuf>,
    /// Claude executable override. The core otherwise resolves it from PATH.
    pub claude_binary: Option<PathBuf>,
    /// Codex executable override. The core otherwise resolves it from PATH.
    pub codex_binary: Option<PathBuf>,
    /// Resource limits for this connection's engine.
    pub limits: Limits,
    /// Require callers to select a named worker from this catalog when set.
    pub profiles: Option<ProfileCatalog>,
    /// Sentence appended to the server instructions, such as a pending plugin update.
    pub update_notice: Option<String>,
}

impl Config {
    /// Start with native executable resolution and default engine limits.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            managed_settings: due_core::oneshot::managed_settings_path(),
            claude_binary: None,
            codex_binary: None,
            limits: Limits::default(),
            profiles: None,
            update_notice: None,
        }
    }

    fn worker(&self, provider: Provider) -> WorkerOptions {
        let mut worker = WorkerOptions::new(provider, &self.cwd);
        worker.binary = self.binary(provider);
        worker.managed_settings.clone_from(&self.managed_settings);
        worker
    }

    fn binary(&self, provider: Provider) -> Option<PathBuf> {
        match provider {
            Provider::Claude => self.claude_binary.clone(),
            Provider::Codex => self.codex_binary.clone(),
        }
    }
}

fn resolve_worker_dir(dir: &Path) -> Result<PathBuf, &'static str> {
    let cwd = dir
        .canonicalize()
        .ok()
        .filter(|cwd| cwd.is_dir())
        .ok_or("the server's working directory could not be resolved to a directory")?;
    let user_home = env::home_dir();
    for (variable, default) in [("CLAUDE_CONFIG_DIR", ".claude"), ("CODEX_HOME", ".codex")] {
        let configured = env::var_os(variable)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        let default = user_home.as_ref().map(|home| home.join(default));
        if configured.into_iter().chain(default).any(|home| {
            home.join("plugins/cache")
                .canonicalize()
                .is_ok_and(|cache| cwd.starts_with(cache))
        }) {
            return Err(
                "the server's working directory is in a host plugin cache. Restart due mcp with --cwd pointing to your workspace",
            );
        }
    }
    Ok(cwd)
}

struct App {
    engine: Engine,
    config: Config,
    profiles: Option<BTreeMap<String, WorkerOptions>>,
    wait_slots: Semaphore,
    blocking_slots: Semaphore,
    run_slots: Semaphore,
    session_slots: Arc<Semaphore>,
    shutdown: CancellationToken,
}

impl App {
    fn select_worker(&self, input: &Spawn) -> Result<WorkerOptions, &'static str> {
        let mut worker = match (&self.profiles, input.provider, input.profile.as_deref()) {
            (Some(profiles), None, Some(name)) => {
                if input.access.is_some() {
                    return Err("access is set by the selected profile");
                }
                profiles.get(name).cloned().ok_or("unknown worker profile")
            }
            (Some(_), _, _) => Err("supply a profile from the server catalog"),
            (None, Some(provider), None) => {
                let mut worker = self.config.worker(provider);
                worker.access = input.access.unwrap_or_default().into();
                Ok(worker)
            }
            (None, _, _) => Err("supply a provider when the server has no profile catalog"),
        }?;
        worker.cwd = resolve_worker_dir(&worker.cwd)?;
        Ok(worker)
    }
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
enum AccessMode {
    #[default]
    Read,
    Edit,
    Inherit,
}

impl From<AccessMode> for Option<Access> {
    fn from(mode: AccessMode) -> Self {
        match mode {
            AccessMode::Read => Some(Access::Read),
            AccessMode::Edit => Some(Access::Edit),
            AccessMode::Inherit => None,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Spawn {
    #[schemars(schema_with = "provider_schema")]
    provider: Option<Provider>,
    profile: Option<String>,
    prompt: String,
    /// Read (default) and edit filter the server environment for secrets.
    /// Edit also allows edits in the working directory. Inherit uses provider defaults and the inherited environment.
    #[serde(default, deserialize_with = "deserialize_spawn_access")]
    #[schemars(with = "AccessMode", default = "AccessMode::default")]
    access: Option<AccessMode>,
    /// Optional execution deadline in milliseconds, including native startup.
    timeout_ms: Option<u64>,
}

fn deserialize_spawn_access<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AccessMode>, D::Error> {
    AccessMode::deserialize(deserializer).map(Some)
}

fn provider_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"type": "string", "enum": [Provider::Claude.as_str(), Provider::Codex.as_str()]})
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Continue {
    /// Live session from a previous spawn in this server process.
    #[schemars(with = "String")]
    session: SessionRef,
    prompt: String,
    /// Optional execution deadline in milliseconds.
    timeout_ms: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Run {
    #[schemars(with = "String")]
    run: RunRef,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Wait {
    #[schemars(with = "Vec<String>")]
    runs: Vec<RunRef>,
    /// Return once any supplied run finishes. Defaults to waiting for all.
    #[serde(default)]
    any: bool,
    /// Observation budget in milliseconds. Defaults to 1000; zero polls.
    #[schemars(range(max = 10000))]
    timeout_ms: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Respond {
    /// Exact token from inspect.interactions[].id or read_items.items[].interaction.
    #[schemars(with = "serde_json::Map<String, Value>")]
    interaction: InteractionRef,
    /// Provider-native response object. Review the request before responding.
    response: serde_json::Map<String, Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Release {
    /// Session to release after collecting its results and items.
    #[schemars(with = "String")]
    session: SessionRef,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Read {
    #[schemars(with = "String")]
    session: SessionRef,
    /// Exclusive cursor, or zero for the beginning of the journal.
    #[serde(default)]
    after: u64,
    /// Maximum number of items in this page. Defaults to 32.
    #[schemars(range(min = 1, max = 256))]
    limit: Option<usize>,
}

fn skill_set() -> tower_mcp::skills::SkillSet {
    use tower_mcp::skills::{SkillBuilder, SkillSet};

    let mut set = SkillSet::new();
    for entry in due_skills::entries() {
        let mut skill =
            SkillBuilder::new(format!("due/{}", entry.skill)).skill_md(entry.content().as_bytes());
        for reference in
            due_skills::files().filter(|f| f.skill == entry.skill && f.kind == "reference")
        {
            skill = skill.file(reference.file, reference.content().as_bytes());
        }
        set = set.skill(skill).expect("valid embedded skill");
    }
    set
}

fn with_update_notice(instructions: impl Into<String>, notice: Option<&str>) -> String {
    let instructions = instructions.into();
    match notice {
        Some(notice) => format!("{instructions}\n\n{notice}"),
        None => instructions,
    }
}

fn router(app: Arc<App>) -> McpRouter {
    let mut spawn_schema =
        serde_json::to_value(schemars::schema_for!(Spawn)).expect("spawn schema serializes");
    let properties = spawn_schema["properties"]
        .as_object_mut()
        .expect("spawn properties");
    let selector = if let Some(profiles) = &app.profiles {
        properties.remove("provider");
        properties.remove("access");
        properties.insert(
            "profile".into(),
            json!({"type":"string","enum":profiles.keys().collect::<Vec<_>>()}),
        );
        "profile"
    } else {
        properties.remove("profile");
        "provider"
    };
    spawn_schema["required"] = json!(["prompt", selector]);

    let catalog_mode = app.profiles.is_some();
    let instructions = if catalog_mode {
        "Spawn a worker, then use its run and session references to inspect, wait, follow up, or read items. Release completed runs to free their slots while keeping the session. Use inspect to find pending interactions and respond with an explicit provider-native decision. Release idle sessions after collecting their results and items."
    } else {
        "For one turn, call run. Use spawn and the resident tools for a worker that needs follow-ups, live items, or permission replies. Both tools default to read access. Inspect and wait using run references, and follow up or read items using session references. Release completed runs to free their slots. Use inspect to find pending interactions and respond with an explicit provider-native decision. Release idle sessions after collecting their results and items. The session tools return redacted documents from sessions on this machine, including ones Due did not start."
    };
    #[cfg(feature = "recall")]
    let instructions = if catalog_mode {
        instructions.to_owned()
    } else {
        format!("{instructions}\n\n{}", due_recall::mcp::RECALL_INSTRUCTIONS)
    };
    let instructions = with_update_notice(instructions, app.config.update_notice.as_deref());
    let router = McpRouter::new()
        .skills(skill_set())
        .server_info("due-mcp", env!("CARGO_PKG_VERSION"))
        .instructions(instructions)
        .tool(
            ToolBuilder::new("spawn")
                .description(format!("Start a worker in the server's working directory using {selector}. \
                    Access defaults to read. Named profiles select their own access. Read and edit filter the server environment for secrets. \
                    Inherit uses provider default permissions and the server's whole environment, with calling-session markers and host integration variables removed. \
                    The result reports access, environment changes by name, Claude deny files, and the native policy Due requested. \
                    Use inspect for policy Codex reported after startup. Follow-ups keep the worker's access."))
                .input_schema(spawn_schema)
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, context: Context, Json(input): Json<Spawn>| async move {
                    let worker = match app.select_worker(&input) {
                        Ok(worker) => worker,
                        Err(message) => return tool_error(json!({"kind":"invalid_input","message":message})),
                    };
                    let mut assignment = Assignment::new(worker, input.prompt);
                    assignment.timeout = input.timeout_ms.map(Duration::from_millis);
                    let snapshot = match app.engine.spawn_with_snapshot(assignment).await {
                        Ok(snapshot) => snapshot,
                        Err(error) => return outcome::<due_core::RunSnapshot>(Err(error)),
                    };
                    if context.is_cancelled() {
                        // The caller never received the references needed to release this worker.
                        let _ = app.engine.interrupt(&snapshot.run).await;
                        let _ = app.engine.release_session(&snapshot.session).await;
                        return tool_error(json!({"kind":"cancelled","message":"spawn request cancelled"}));
                    }
                    structured(snapshot)
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("follow_up")
                .description("Start another turn with the live session's access after its previous run settles.")
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Continue>| async move {
                    let mut follow_up = FollowUp::new(input.prompt);
                    follow_up.timeout = input.timeout_ms.map(Duration::from_millis);
                    outcome(app.engine.follow_up(input.session, follow_up).await.and_then(|run| app.engine.inspect(&run)))
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("inspect")
                .description("Read a run snapshot, including any pending interactions and terminal result.")
                .read_only()
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Run>| async move {
                    outcome(app.engine.inspect(&input.run))
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("wait")
                .description("Observe completion of one or more runs for up to 10 seconds. Expiry or cancellation leaves the runs active. Combine runs in one wait or poll with timeout_ms: 0 to avoid the pending wait limit.")
                .read_only()
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, context: Context, Json(input): Json<Wait>| async move {
                    let timeout_ms = input.timeout_ms.unwrap_or(1000);
                    if timeout_ms > 10_000 {
                        return tool_error(json!({"kind":"invalid_input","message":"timeout_ms must be at most 10000"}));
                    }
                    let _permit = if timeout_ms == 0 {
                        None
                    } else {
                        match app.wait_slots.try_acquire() {
                            Ok(permit) => Some(permit),
                            Err(_) => return tool_error(json!({"kind":"busy","message":"too many pending wait calls; wait on several runs together or poll with timeout_ms: 0"})),
                        }
                    };
                    let mut options = WaitOptions::default();
                    options.until = if input.any { WaitUntil::Any } else { WaitUntil::All };
                    options.timeout = Some(Duration::from_millis(timeout_ms));
                    let _blocking = if timeout_ms == 0 {
                        None
                    } else {
                        match app.blocking_slots.try_acquire() {
                            Ok(permit) => Some(permit),
                            Err(_) => return tool_error(json!({"kind":"busy","message":"too many pending waits or controls; wait on several runs together or poll with timeout_ms: 0"})),
                        }
                    };
                    // The transport suppresses the cancelled reply but lets the handler finish.
                    // Dropping the observation here releases both permits and leaves the runs active.
                    tokio::select! {
                        _ = context.cancelled() => tool_error(json!({"kind":"cancelled","message":"wait request cancelled"})),
                        result = app.engine.wait(&input.runs, options) => outcome(result),
                    }
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("interrupt")
                .description("Interrupt this exact run and wait for its settlement.")
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Run>| async move {
                    let Ok(_slot) = app.blocking_slots.try_acquire() else {
                        return tool_error(json!({"kind":"busy","message":"too many pending waits or controls; retry after one settles"}));
                    };
                    outcome(app.engine.interrupt(&input.run).await)
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("respond")
                .description("Submit a provider-native decision to an exact pending interaction.")
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Respond>| async move {
                    outcome(app.engine.respond(&input.interaction, Value::Object(input.response)).await)
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("release_run")
                .description("Release a finished run and free its slot. Collect its result before release. The worker and session journal remain available.")
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Run>| async move {
                    outcome(app.engine.release_run(&input.run).map(|()| json!({"released":true})))
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("release_session")
                .description("Close an idle or ended worker and discard its retained runs and items. Read them before release.")
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Release>| async move {
                    let Ok(_slot) = app.blocking_slots.try_acquire() else {
                        return tool_error(json!({"kind":"busy","message":"too many pending waits or controls; retry after one settles"}));
                    };
                    outcome(app.engine.release_session_with_report(&input.session).await.map(|report| {
                        match report.exit_error {
                            Some(message) => json!({"released":true,"exit_error":message}),
                            None => json!({"released":true}),
                        }
                    }))
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("read_items")
                .description("Read an available page of full session items after a cursor. Use the returned cursor for the next page.")
                .read_only()
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Read>| async move {
                    let mut reader = match app.engine.subscribe(&input.session, input.after) {
                        Ok(reader) => reader,
                        Err(error) => return outcome::<due_core::SessionPage>(Err(error)),
                    };
                    match reader.read_available(input.limit.unwrap_or(32)) {
                        Ok(page) => structured(page),
                        Err(error) => tool_error(serde_json::to_value(error)?),
                    }
                })
                .build(),
        );
    if catalog_mode {
        return router;
    }
    #[cfg(feature = "recall")]
    let router = router.merge(due_recall::mcp::router_with_session_last(
        due_recall::Ctx::from_env(),
        due_recall::mcp::ServeOpts::default(),
        "recall_",
        app.shutdown.clone(),
    ));
    sessions::add_tools(router.tool(turn::tool(app.clone())), app)
}

fn structured(value: impl Serialize) -> tower_mcp::Result<CallToolResult> {
    let value = serde_json::to_value(value)?;
    let mut result = CallToolResult::text(serde_json::to_string(&value)?);
    result.structured_content = Some(value);
    Ok(result)
}

fn tool_error(error: Value) -> tower_mcp::Result<CallToolResult> {
    let mut result = structured(json!({"error": error}))?;
    result.is_error = true;
    Ok(result)
}

fn invalid_input(message: &str) -> tower_mcp::Result<CallToolResult> {
    tool_error(json!({"kind":"invalid_input","message":message}))
}

fn outcome<T: Serialize>(result: Result<T, due_core::Error>) -> tower_mcp::Result<CallToolResult> {
    match result {
        Ok(value) => structured(value),
        Err(error) => tool_error(json!({"kind":error.kind,"message":error.message})),
    }
}

/// Serve one MCP connection on caller-supplied streams.
///
/// EOF, a transport error, or completion of `shutdown` ends the connection
/// and settles its runs and workers. Await this future through shutdown to receive
/// cleanup errors.
pub async fn serve<R, W>(
    config: Config,
    reader: R,
    writer: W,
    shutdown: impl Future<Output = ()>,
) -> Result<(), BoxError>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let (app, mut transport, tasks) = connection(config)?;
    let handle = transport.handle();
    serve_connection(
        &app,
        &tasks,
        transport.run_with_streams(reader, writer),
        handle.stopping(),
        shutdown,
    )
    .await
}

/// Serve one MCP connection on the process's stdin and stdout.
///
/// Use this entry point when the MCP server owns both streams. On Unix, pipe
/// and socket descriptors can temporarily become nonblocking.
pub async fn serve_stdio(
    config: Config,
    shutdown: impl Future<Output = ()>,
) -> Result<(), BoxError> {
    let (app, transport, tasks) = connection(config)?;
    let mut transport = transport.pipes(StdioPipes::Shared);
    let handle = transport.handle();
    serve_connection(&app, &tasks, transport.run(), handle.stopping(), shutdown).await
}

fn connection(
    mut config: Config,
) -> Result<(Arc<App>, StdioTransport, LiveTaskExecutionHandle), BoxError> {
    let profiles = config
        .profiles
        .take()
        .map(|catalog| catalog.resolve(&config))
        .transpose()?;
    let app = Arc::new(App {
        engine: Engine::new(config.limits.clone())?,
        config,
        profiles,
        // Long observations leave room to initiate a control. A control
        // awaiting native settlement must also leave room for a response.
        wait_slots: Semaphore::new(MAX_CONCURRENT_REQUESTS - 2),
        blocking_slots: Semaphore::new(MAX_CONCURRENT_REQUESTS - 1),
        run_slots: Semaphore::new(MAX_CONCURRENT_RUNS as usize),
        session_slots: Arc::new(Semaphore::new(MAX_SESSION_QUERIES)),
        shutdown: CancellationToken::new(),
    });
    // Leave the same request headroom for resident tools in both modes.
    let request_limit = if app.profiles.is_some() {
        MAX_CONCURRENT_REQUESTS
    } else {
        let limit = MAX_CONCURRENT_REQUESTS + MAX_CONCURRENT_RUNS as usize + MAX_SESSION_QUERIES;
        #[cfg(feature = "recall")]
        let limit = limit + due_recall::mcp::MAX_CONCURRENT_QUERIES;
        limit
    };
    let router = router(app.clone());
    let tasks = router.live_task_execution_handle();
    let transport = StdioTransport::without_server_notifications(router)
        .protocol_support(ProtocolSupport::stable())
        .max_concurrent_requests(request_limit)
        .drain_timeout(drain_timeout());
    Ok((app, transport, tasks))
}

async fn serve_connection(
    app: &App,
    tasks: &LiveTaskExecutionHandle,
    serving: impl Future<Output = tower_mcp::Result<()>>,
    stopping: impl Future<Output = ()>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), BoxError> {
    let transport = {
        let mut serving = std::pin::pin!(serving);
        tokio::select! {
            biased;
            () = shutdown => Ok(()),
            result = &mut serving => result,
            () = stopping => {
                // EOF can arrive while a tool is still waiting on a worker.
                let (transport, cleanup) = tokio::join!(serving, cleanup(app, tasks));
                return settle(transport, cleanup);
            }
        }
    };
    settle(transport, cleanup(app, tasks).await)
}

async fn cleanup(app: &App, tasks: &LiveTaskExecutionHandle) -> Result<(), BoxError> {
    tasks.close_admission();
    app.shutdown.cancel();
    tasks.cancel_all("server shutdown");
    let drain_runs = async {
        // New calls see the shutdown signal after acquiring a slot and do not
        // start a provider. Taking all slots waits for admitted runs to settle.
        let (slots, ()) = tokio::join!(
            app.run_slots.acquire_many(MAX_CONCURRENT_RUNS),
            tasks.drained()
        );
        let _slots = slots.expect("run semaphore stays open");
    };
    let (workers, runs) = tokio::join!(
        app.engine.shutdown(),
        tokio::time::timeout(drain_timeout(), drain_runs)
    );
    let run_error = runs.is_err().then_some("one-shot runs did not settle");
    match (workers, run_error) {
        (Err(error), Some(runs)) => Err(format!("worker cleanup failed: {error}; {runs}").into()),
        (Err(error), None) => Err(error.into()),
        (Ok(()), Some(runs)) => Err(runs.into()),
        (Ok(()), None) => Ok(()),
    }
}

fn settle(transport: tower_mcp::Result<()>, cleanup: Result<(), BoxError>) -> Result<(), BoxError> {
    match (transport, cleanup) {
        (Err(transport), Err(cleanup)) => Err(format!("{transport}; {cleanup}").into()),
        (Err(error), _) => Err(error.into()),
        (_, Err(error)) => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod update_notice_tests {
    use super::with_update_notice;

    #[test]
    fn appends_the_notice_after_a_blank_line() {
        assert_eq!(with_update_notice("a", None), "a");
        assert_eq!(with_update_notice("a", Some("b")), "a\n\nb");
    }
}
