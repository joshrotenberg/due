use std::{
    io,
    num::NonZeroU8,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use due_session::{
    Holders, Kind, Machine, Query, Roots, SessionError, SessionFile, Wait, find,
    json as session_json, redact::redact_value, sessions, status_of,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_mcp::{
    CallToolResult, McpRouter, ToolBuilder,
    extract::{Context, Json, State},
};

use super::{App, invalid_input, structured, tool_error};

const DEFAULT_WAIT_MS: u64 = 1_000;
const MAX_WAIT_MS: u64 = 10_000;
const WAIT_SLICE: Duration = Duration::from_millis(100);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {
    /// Maximum matching non-pilot sessions (default 20). Matching pilots are additional.
    n: Option<usize>,
    /// Include sessions written within this many hours. Defaults to 24.
    #[schemars(range(min = 0))]
    hours: Option<f64>,
    /// Only show sessions in the server's working directory.
    #[serde(default)]
    here: bool,
    /// Match any of these session states. Omit to include every state.
    #[serde(default)]
    #[schemars(schema_with = "states_schema")]
    state: Option<Vec<String>>,
    /// Omit this exact session ID, for example the caller's own ID.
    exclude: Option<String>,
    /// UTF-16 units of redacted prompt text before truncation. Defaults to 160.
    #[schemars(range(min = 1, max = 255))]
    prompt_chars: Option<NonZeroU8>,
    /// Include the transcript file path in each row.
    #[serde(default)]
    files: bool,
    /// Include every session file. Omit n and hours when this is true.
    #[serde(default)]
    all: bool,
}

fn states_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "array", "minItems": 1,
        "items": {"type": "string", "enum": due_session::State::ALL.map(due_session::State::name)}
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Show {
    /// Full session ID or unique prefix.
    id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum MessageType {
    Prompt,
    Answer,
    Note,
    Tool,
}

impl From<MessageType> for Kind {
    fn from(value: MessageType) -> Self {
        match value {
            MessageType::Prompt => Self::Prompt,
            MessageType::Answer => Self::Answer,
            MessageType::Note => Self::Note,
            MessageType::Tool => Self::Tool,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Last {
    /// Full session ID or unique prefix.
    id: String,
    /// Number of turns or messages. Defaults to 1 turn or 10 messages.
    n: Option<usize>,
    /// Count back from this turn, including it.
    turn: Option<usize>,
    /// Include the tools used by each turn in order.
    #[serde(default)]
    steps: bool,
    /// Cut text after this many UTF-16 units. Defaults to 4000. Zero omits the cut.
    chars: Option<usize>,
    /// Return messages of these types instead of turns.
    #[schemars(length(min = 1))]
    types: Option<Vec<MessageType>>,
    /// Count only turns that a person or a headless caller started.
    #[serde(default)]
    no_harness: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WaitInput {
    /// Full session ID or unique prefix.
    id: String,
    /// Observation budget in milliseconds. Defaults to 1000. Zero polls.
    #[schemars(range(max = MAX_WAIT_MS))]
    timeout_ms: Option<u64>,
}

pub(super) fn add_tools(router: McpRouter, app: Arc<App>) -> McpRouter {
    router
        .tool(
            ToolBuilder::new("session_list")
                .description(format!("List local Claude Code and Codex sessions and their status, including sessions Due did not start. The entire result is redacted. Use session_show for one known session.\n\n{}", due_session::LIST_FIELDS))
                .read_only()
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, context: Context, Json(input): Json<List>| async move {
                    list(&app, context, input).await
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("session_show")
                .description("Return the redacted status of one local session by ID or unique prefix. Use session_last to read its turn history.")
                .read_only()
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, context: Context, Json(input): Json<Show>| async move {
                    by_id(&app, context, input.id, |roots, file, cancelled| {
                        let holders = holders(roots)?;
                        if cancelled() {
                            return Ok(Value::Null);
                        }
                        let row = status_of(&file, &holders, SystemTime::now())
                            .map_err(|error| unread(&file, &error))?;
                        Ok(redacted_status(&[row], true))
                    }).await
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("session_last")
                .description("Read redacted turns or selected messages of a local session by ID or unique prefix. Use read_items for the live item journal of a resident worker.")
                .read_only()
                .extractor_handler(app.clone(), |State(app): State<Arc<App>>, context: Context, Json(input): Json<Last>| async move {
                    last(&app, context, input).await
                })
                .build(),
        )
        .tool(
            ToolBuilder::new("session_wait")
                .description("Wait up to 10 seconds for a local session's open turn by ID or unique prefix. Return the redacted turn status and answer. An expired wait returns end: open. Use wait for resident run references.")
                .read_only()
                .extractor_handler(app, |State(app): State<Arc<App>>, context: Context, Json(input): Json<WaitInput>| async move {
                    wait(&app, context, input).await
                })
                .build(),
        )
}

fn holders(roots: &Roots) -> Result<Holders, SessionError> {
    Holders::read(roots, &Machine).map_err(|error| SessionError::Failed {
        message: error.to_string(),
        session_id: None,
    })
}

fn unread(file: &SessionFile, error: &io::Error) -> SessionError {
    SessionError::Failed {
        message: format!("{}: {error}", file.path.display()),
        session_id: Some(file.id.clone()),
    }
}

async fn list(app: &App, context: Context, input: List) -> tower_mcp::Result<CallToolResult> {
    if input.all && (input.n.is_some() || input.hours.is_some()) {
        return invalid_input("all conflicts with n and hours");
    }
    let Ok(within) = Duration::try_from_secs_f64(input.hours.unwrap_or(24.0) * 3600.0) else {
        return invalid_input("hours must be a number of hours, zero or more");
    };
    if input.state.as_ref().is_some_and(Vec::is_empty) {
        return invalid_input("state must contain at least one session state");
    }
    let states = match input
        .state
        .unwrap_or_default()
        .iter()
        .map(|name| name.parse::<due_session::State>())
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(states) => states,
        Err(error) => return invalid_input(&error),
    };
    let cwd = input.here.then(|| app.config.cwd.clone());
    blocking(app, context, move |roots, cancelled| {
        let now = SystemTime::now();
        let here = cwd
            .map(|cwd| cwd.canonicalize())
            .transpose()
            .map_err(|error| SessionError::Failed {
                message: format!("current directory: {error}"),
                session_id: None,
            })?;
        let mut query = Query::new(if input.all {
            usize::MAX
        } else {
            input.n.unwrap_or(20)
        });
        query.within = (!input.all).then_some(within);
        query.here = here;
        query.every_file = input.all;
        query.states = states;
        query.exclude = input.exclude;
        query.prompt_chars = input.prompt_chars.unwrap_or(Query::DEFAULT_PROMPT_CHARS);
        let holders = holders(roots)?;
        if cancelled() {
            return Ok(Value::Null);
        }
        let rows = sessions(roots, &holders, &query, now)
            .map_err(|error| unread(&error.file, &error.error))?;
        Ok(redacted_status(&rows, input.files))
    })
    .await
}

fn redacted_status(rows: &[due_session::Status], files: bool) -> Value {
    let mut document = session_json::list_status(rows, files);
    // The reader already redacted each preview before truncation. Redacting
    // an assignment again could expand a partial marker beyond the limit.
    for row in document["sessions"].as_array_mut().expect("status rows") {
        let preview = row["last_prompt"].take();
        redact_value(row);
        row["last_prompt"] = preview;
    }
    document
}

async fn last(app: &App, context: Context, input: Last) -> tower_mcp::Result<CallToolResult> {
    if input.types.as_ref().is_some_and(Vec::is_empty) {
        return invalid_input("types must contain at least one message type");
    }
    by_id(app, context, input.id, move |_, file, cancelled| {
        let turns = due_session::last(&file).map_err(|error| unread(&file, &error))?;
        if cancelled() {
            return Ok(Value::Null);
        }
        let types = input
            .types
            .map(|types| types.into_iter().map(Kind::from).collect::<Vec<_>>());
        let mut options = session_json::LastOptions::new(input.chars.unwrap_or(4000));
        options.count = input.n;
        options.turn = input.turn;
        options.steps = input.steps;
        options.types = types.as_deref();
        options.no_harness = input.no_harness;
        let mut document = session_json::last(&file, turns, &options);
        redact_value(&mut document);
        Ok(document)
    })
    .await
}

async fn wait(app: &App, context: Context, input: WaitInput) -> tower_mcp::Result<CallToolResult> {
    let timeout_ms = input.timeout_ms.unwrap_or(DEFAULT_WAIT_MS);
    if timeout_ms > MAX_WAIT_MS {
        return invalid_input("timeout_ms must be at most 10000");
    }
    let began = Instant::now();
    let budget = Duration::from_millis(timeout_ms);
    by_id(app, context, input.id, move |roots, file, cancelled| {
        let mut wait = Wait::open(&file, roots, &Machine).map_err(|error| unread(&file, &error))?;
        let done = loop {
            if cancelled() {
                return Ok(Value::Null);
            }
            let left = budget.saturating_sub(began.elapsed());
            if let Some(done) = wait
                .poll(left.min(WAIT_SLICE))
                .map_err(|error| unread(&file, &error))?
            {
                break done;
            }
            if began.elapsed() >= budget {
                break wait.give_up();
            }
        };
        let mut document = session_json::wait(&file, &done, began.elapsed());
        redact_value(&mut document);
        Ok(document)
    })
    .await
}

async fn by_id(
    app: &App,
    context: Context,
    id: String,
    query: impl FnOnce(&Roots, SessionFile, &dyn Fn() -> bool) -> Result<Value, SessionError>
    + Send
    + 'static,
) -> tower_mcp::Result<CallToolResult> {
    if id.contains(['/', '\\']) || id.ends_with(".jsonl") || id.ends_with(".zst") {
        return invalid_input("id must be a full session ID or a unique prefix");
    }
    blocking(app, context, move |roots, cancelled| {
        let file = find(roots, &id).map_err(SessionError::Refused)?;
        if cancelled() {
            return Ok(Value::Null);
        }
        query(roots, file, cancelled)
    })
    .await
}

/// Run a query that returns a redacted document. Query errors are redacted here.
async fn blocking(
    app: &App,
    context: Context,
    query: impl FnOnce(&Roots, &dyn Fn() -> bool) -> Result<Value, SessionError> + Send + 'static,
) -> tower_mcp::Result<CallToolResult> {
    let Ok(slot) = app.session_slots.clone().try_acquire_owned() else {
        return tool_error(json!({"kind":"busy","message":"too many pending session queries"}));
    };
    let request = context.cancellation_token();
    let shutdown = app.shutdown.clone();
    let work = {
        let request = request.clone();
        let shutdown = shutdown.clone();
        tokio::task::spawn_blocking(move || {
            // The async request can finish before blocking I/O returns.
            let _slot = slot;
            let cancelled = || request.is_cancelled() || shutdown.is_cancelled();
            if cancelled() {
                return cancelled_query();
            }
            let result = query(&Roots::from_env(), &cancelled);
            if cancelled() {
                return cancelled_query();
            }
            match result {
                Ok(document) => structured(document),
                Err(error) => {
                    let mut document = session_json::error(&error);
                    document["kind"] = document["outcome"].clone();
                    redact_value(&mut document);
                    tool_error(document)
                }
            }
        })
    };
    tokio::select! {
        () = request.cancelled() => cancelled_query(),
        () = shutdown.cancelled() => cancelled_query(),
        result = work => match result {
            Ok(result) => result,
            Err(_) => tool_error(json!({"kind":"failed","message":"session query did not finish"})),
        }
    }
}

fn cancelled_query() -> tower_mcp::Result<CallToolResult> {
    tool_error(json!({"kind":"cancelled","message":"session query cancelled"}))
}
