//! The session tools: start, list, status, capture, stop and kill.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use regia::agent::Status;
use regia::fleet::{FleetError, SessionInfo};
use regia::pane::Capture;
use regia::{Fleet, PaneError, Query, SessionError};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tower_mcp::{CallToolResult, Tool, ToolBuilder};

use crate::error::{Failure, reply};
use crate::plugins::{Plugins, Spec};
use crate::view::{KeyboardView, SessionView};

/// How long `start` waits for a program to draw its screen.
const START_WAIT: Duration = Duration::from_secs(60);
/// How long `stop` lets a program exit before killing it.
const STOP_WAIT: Duration = Duration::from_secs(10);
/// The longest wait a call may ask for.
const MAX_WAIT: Duration = Duration::from_secs(600);
/// The most scrollback `capture` returns.
const MAX_HISTORY: u32 = 10_000;

/// What every tool works on.
pub(crate) struct App {
    pub fleet: Fleet,
    pub plugins: Plugins,
}

impl App {
    /// A session by name, from the listing.
    async fn info(&self, name: &str) -> Result<SessionInfo, Failure> {
        let infos = self.fleet.list().await?;
        infos
            .into_iter()
            .find(|info| info.name == name)
            .ok_or_else(|| Failure::not_found(name))
    }

    /// A listed session with its status, or None if it has gone since
    /// the listing.
    async fn view(&self, info: SessionInfo) -> Option<SessionView> {
        if !info.alive {
            let status = Status::Exited(info.exit).into();
            return Some(SessionView::new(info, Some(status), None));
        }
        if !info.known {
            return Some(SessionView::new(info, None, None));
        }
        let status = match self.fleet.get(&info.name).await {
            Ok(session) => session.status().await.map_err(FleetError::from),
            Err(error) => Err(error),
        };
        match status {
            Ok(status) => Some(SessionView::new(info, Some(status.into()), None)),
            Err(error) if gone(&error) => None,
            Err(error) => Some(SessionView::new(info, None, Some(error.to_string()))),
        }
    }

    async fn describe(&self, name: &str) -> Result<SessionView, Failure> {
        let info = self.info(name).await?;
        self.view(info)
            .await
            .ok_or_else(|| Failure::not_found(name))
    }
}

fn gone(error: &FleetError) -> bool {
    matches!(
        error,
        FleetError::NotFound(_)
            | FleetError::Pane(PaneError::Gone)
            | FleetError::Session(SessionError::Pane(PaneError::Gone))
    )
}

/// The tools, each named with `prefix` in front.
pub(crate) fn tools(app: &Arc<App>, prefix: &str) -> Vec<Tool> {
    let named = |name: &str| ToolBuilder::new(format!("{prefix}{name}"));
    vec![
        json_tool(
            app,
            named("start").description(format!(
                "Start a program in a new session and wait until it has drawn its screen. \
                 Answers with the session and its status. A program that asks a question first, \
                 such as whether to trust the folder, has started: its status is dialog. \
                 If the wait runs out the session keeps starting: check it with {prefix}status \
                 or end it with {prefix}kill."
            )),
            start,
        ),
        json_tool(
            app,
            named("list")
                .description(
                    "List the sessions on this server, each with its status. \
                     With no arguments, every session.",
                )
                .read_only(),
            list,
        ),
        json_tool(
            app,
            named("status")
                .description(
                    "One session: what its program is doing, who else is attached to it, \
                     and its last turn.",
                )
                .read_only(),
            status,
        ),
        text_tool(
            app,
            named("capture")
                .description(
                    "A session's visible screen as plain text, with scrollback above it \
                     if asked for.",
                )
                .read_only(),
            capture,
        ),
        json_tool(
            app,
            named("stop")
                .description(
                    "Ask a session's program to exit and wait for it, then end the session. \
                     A program that does not exit in time is killed.",
                )
                .destructive(),
            stop,
        ),
        json_tool(
            app,
            named("kill")
                .description("End a session and its program at once.")
                .destructive(),
            kill,
        ),
    ]
}

/// A tool that answers with one JSON object.
fn json_tool<I, O, F, Fut>(app: &Arc<App>, builder: ToolBuilder, run: F) -> Tool
where
    I: JsonSchema + DeserializeOwned + Send + 'static,
    O: Serialize + 'static,
    F: Fn(Arc<App>, I) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<O, Failure>> + Send + 'static,
{
    tool(app, builder, run, reply)
}

/// A tool that answers with plain text.
fn text_tool<I, F, Fut>(app: &Arc<App>, builder: ToolBuilder, run: F) -> Tool
where
    I: JsonSchema + DeserializeOwned + Send + 'static,
    F: Fn(Arc<App>, I) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, Failure>> + Send + 'static,
{
    tool(app, builder, run, |result| match result {
        Ok(text) => CallToolResult::text(text),
        Err(failure) => failure.into_result(),
    })
}

/// A tool that reads its arguments as `I`. Missing arguments are read as
/// an empty object, and arguments that are not an `I` fail as
/// `invalid_input`, like every other failure.
fn tool<I, O, F, Fut>(
    app: &Arc<App>,
    builder: ToolBuilder,
    run: F,
    finish: fn(Result<O, Failure>) -> CallToolResult,
) -> Tool
where
    I: JsonSchema + DeserializeOwned + Send + 'static,
    O: 'static,
    F: Fn(Arc<App>, I) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<O, Failure>> + Send + 'static,
{
    let app = app.clone();
    builder
        .input_schema(schema::<I>())
        .handler(move |arguments: Value| {
            let running = parse::<I>(arguments).map(|input| run(app.clone(), input));
            async move {
                Ok(match running {
                    Ok(running) => finish(running.await),
                    Err(failure) => failure.into_result(),
                })
            }
        })
        .build()
}

/// The schema of a tool's arguments: the type's own, without its Rust
/// name, and with each description on one line.
fn schema<I: JsonSchema>() -> Value {
    fn unwrap(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                if let Some(Value::String(text)) = fields.get_mut("description") {
                    *text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                }
                fields.values_mut().for_each(unwrap);
            }
            Value::Array(items) => items.iter_mut().for_each(unwrap),
            _ => {}
        }
    }
    let mut schema = serde_json::to_value(schemars::schema_for!(I))
        .unwrap_or_else(|_| serde_json::json!({"type": "object"}));
    if let Some(fields) = schema.as_object_mut() {
        fields.remove("title");
    }
    unwrap(&mut schema);
    schema
}

fn parse<I: DeserializeOwned>(arguments: Value) -> Result<I, Failure> {
    let arguments = match arguments {
        Value::Null => Value::Object(Map::new()),
        other => other,
    };
    serde_json::from_value(arguments).map_err(|error| Failure::invalid(error.to_string()))
}

/// The wait a call asked for, or `default`.
fn wait(timeout_ms: Option<u64>, default: Duration) -> Result<Duration, Failure> {
    match timeout_ms.map(Duration::from_millis) {
        None => Ok(default),
        Some(wait) if wait <= MAX_WAIT => Ok(wait),
        Some(_) => Err(Failure::invalid(format!(
            "timeout_ms must be at most {}",
            MAX_WAIT.as_millis()
        ))),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Start {
    /// A name for the session, unique on this server: 1 to 64 letters,
    /// digits, '-' or '_'.
    name: String,
    /// The plugin to run, such as `shell`.
    plugin: String,
    /// The directory the program starts in, as an absolute path. Defaults
    /// to the server's working directory.
    cwd: Option<String>,
    /// Labels to select the session by later.
    #[serde(default)]
    labels: BTreeMap<String, String>,
    /// An agent session id to resume, instead of starting a new one.
    resume: Option<String>,
    /// How long to wait for the program to draw its screen, in
    /// milliseconds. Defaults to 60000, at most 600000.
    timeout_ms: Option<u64>,
}

async fn start(app: Arc<App>, input: Start) -> Result<SessionView, Failure> {
    let limit = wait(input.timeout_ms, START_WAIT)?;
    let cwd = match input.cwd {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            if !dir.is_absolute() {
                return Err(Failure::invalid("cwd must be an absolute path"));
            }
            if !dir.is_dir() {
                return Err(Failure::invalid(format!(
                    "cwd {} is not a directory",
                    dir.display()
                )));
            }
            dir
        }
        None => std::env::current_dir().map_err(|error| {
            Failure::failed(format!("the server has no working directory: {error}"))
        })?,
    };
    let Some(starter) = app.plugins.starter(&input.plugin) else {
        let known: Vec<_> = app.plugins.names().collect();
        return Err(Failure::invalid(format!(
            "no plugin named {:?}; this server has: {}",
            input.plugin,
            known.join(", ")
        )));
    };
    let name = input.name.clone();
    let spec = Spec {
        name: input.name,
        cwd,
        labels: input.labels,
        resume: input.resume,
    };
    // A task of its own, so that a call that is cancelled leaves a whole
    // session behind rather than half of one.
    let session = match tokio::spawn(starter(app.fleet.clone(), spec)).await {
        Ok(Ok(session)) => session,
        Ok(Err(error)) => return Err(error.into()),
        Err(stopped) => return Err(Failure::failed(stopped.to_string())),
    };
    match tokio::time::timeout(limit, session.started()).await {
        Err(_) => Err(Failure::new(
            "timeout",
            format!(
                "session {name:?} did not finish starting within {} ms and is still starting",
                limit.as_millis()
            ),
        )),
        Ok(Err(error)) => Err(error.into()),
        // Nothing to drive: report what the program left and end the session.
        Ok(Ok(Status::Exited(code))) => {
            let screen = session.capture().await.unwrap_or_default();
            let _ = app.fleet.kill(&Query::all().name(&name)).await;
            Err(SessionError::ExitedAtStartup { code, screen }.into())
        }
        Ok(Ok(_)) => app.describe(&name).await,
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct List {
    /// Only the sessions with these names.
    names: Option<Vec<String>>,
    /// Only sessions that have every one of these labels.
    #[serde(default)]
    labels: BTreeMap<String, String>,
    /// Only sessions of this plugin.
    plugin: Option<String>,
    /// Only sessions whose program is running.
    #[serde(default)]
    alive: bool,
    /// Only sessions waiting for a prompt.
    #[serde(default)]
    ready: bool,
}

#[derive(Debug, Serialize)]
struct Listing {
    sessions: Vec<SessionView>,
}

async fn list(app: Arc<App>, input: List) -> Result<Listing, Failure> {
    let mut query = Query::all();
    if let Some(names) = input.names {
        query = query.names(names);
    }
    for (name, value) in input.labels {
        query = query.label(name, value);
    }
    if let Some(plugin) = input.plugin {
        query = query.agent(plugin);
    }
    if input.alive || input.ready {
        query = query.alive();
    }
    let infos = app.fleet.list().await?;
    let matched = infos.into_iter().filter(|info| query.matches(info));
    let views = join_all(matched.map(|info| app.view(info))).await;
    let ready = |view: &SessionView| view.status.as_ref().is_some_and(|status| status.is_ready());
    Ok(Listing {
        sessions: views
            .into_iter()
            .flatten()
            .filter(|view| !input.ready || ready(view))
            .collect(),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Named {
    /// The session's name.
    name: String,
}

#[derive(Debug, Serialize)]
struct Detail {
    #[serde(flatten)]
    session: SessionView,
    #[serde(skip_serializing_if = "Option::is_none")]
    keyboard: Option<KeyboardView>,
    /// The last turn submitted to the session, as `session/mark`.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_turn: Option<String>,
}

async fn status(app: Arc<App>, input: Named) -> Result<Detail, Failure> {
    let view = app.describe(&input.name).await?;
    if view.unknown_plugin {
        return Ok(Detail {
            session: view,
            keyboard: None,
            last_turn: None,
        });
    }
    let session = app.fleet.get(&input.name).await?;
    let keyboard = session.keyboard().await?;
    let last_turn = session.last_turn().await?;
    Ok(Detail {
        session: view,
        keyboard: Some(keyboard.into()),
        last_turn: last_turn.map(|turn| turn.to_string()),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Screen {
    /// The session's name.
    name: String,
    /// Also this many lines of scrollback above the screen, at most
    /// 10000.
    history: Option<u32>,
}

async fn capture(app: Arc<App>, input: Screen) -> Result<String, Failure> {
    let history = input.history.unwrap_or(0);
    if history > MAX_HISTORY {
        return Err(Failure::invalid(format!(
            "history must be at most {MAX_HISTORY}"
        )));
    }
    // Only sessions regia started, not everything on the tmux server.
    app.info(&input.name).await?;
    let pane = app.fleet.server().pane(&input.name).await?;
    let screen = pane.capture(Capture::visible().history(history)).await?;
    Ok(screen.text())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Stop {
    /// The session's name.
    name: String,
    /// How long the program gets to exit before it is killed, in
    /// milliseconds. Defaults to 10000, at most 600000.
    timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Ended {
    name: String,
    /// The agent's own id for the session, to resume it with.
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    /// The program's exit status, if it exited and tmux knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    exit: Option<i32>,
    /// The program was killed rather than exiting by itself.
    killed: bool,
}

async fn stop(app: Arc<App>, input: Stop) -> Result<Ended, Failure> {
    let limit = wait(input.timeout_ms, STOP_WAIT)?;
    let name = input.name;
    let session = app.fleet.get(&name).await?;
    let query = Query::all().name(&name);
    if let Status::Exited(exit) = session.status().await? {
        app.fleet.kill(&query).await?;
        return Ok(Ended {
            name,
            session_id: session.session_id(),
            exit,
            killed: false,
        });
    }
    match tokio::time::timeout(limit, app.fleet.stop(&query)).await {
        Ok(Ok(mut stopped)) => match stopped.pop() {
            Some((_, Ok(stopped))) => Ok(Ended {
                name,
                session_id: stopped.session_id,
                exit: stopped.exit,
                killed: false,
            }),
            Some((_, Err(error))) => Err(error.into()),
            None => Err(Failure::not_found(&name)),
        },
        Ok(Err(error)) => Err(error.into()),
        Err(_) => {
            app.fleet.kill(&query).await?;
            Ok(Ended {
                name,
                session_id: session.session_id(),
                exit: None,
                killed: true,
            })
        }
    }
}

async fn kill(app: Arc<App>, input: Named) -> Result<Ended, Failure> {
    let killed = app.fleet.kill(&Query::all().name(&input.name)).await?;
    if killed.is_empty() {
        return Err(Failure::not_found(&input.name));
    }
    Ok(Ended {
        name: input.name,
        session_id: None,
        exit: None,
        killed: true,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn missing_arguments_are_an_empty_object() {
        let all: List = parse(Value::Null).unwrap();
        assert!(all.names.is_none() && all.labels.is_empty() && !all.ready);
        let some: List = parse(json!({"names": ["a"], "ready": true})).unwrap();
        assert_eq!(some.names.as_deref(), Some(&["a".to_owned()][..]));
        assert!(some.ready);
    }

    #[test]
    fn arguments_of_the_wrong_shape_are_invalid_input() {
        let missing = parse::<Named>(Value::Null).unwrap_err();
        assert_eq!(missing.kind(), "invalid_input");
        let unknown = parse::<Named>(json!({"name": "a", "nmae": "b"})).unwrap_err();
        assert_eq!(unknown.kind(), "invalid_input");
        let wrong = parse::<Stop>(json!({"name": "a", "timeout_ms": "soon"})).unwrap_err();
        assert_eq!(wrong.kind(), "invalid_input");
    }

    #[test]
    fn a_schema_has_one_line_descriptions_and_no_rust_name() {
        let start = schema::<Start>();
        assert!(start.get("title").is_none());
        assert_eq!(start["type"], "object");
        assert_eq!(start["required"], json!(["name", "plugin"]));
        assert_eq!(start["additionalProperties"], false);
        assert_eq!(
            start["properties"]["name"]["description"],
            "A name for the session, unique on this server: 1 to 64 letters, digits, '-' or '_'."
        );
        assert!(schema::<List>().get("required").is_none());
    }

    #[test]
    fn a_wait_has_a_default_and_a_limit() {
        assert_eq!(wait(None, STOP_WAIT).unwrap(), STOP_WAIT);
        assert_eq!(wait(Some(0), STOP_WAIT).unwrap(), Duration::ZERO);
        assert_eq!(wait(Some(600_000), STOP_WAIT).unwrap(), MAX_WAIT);
        assert_eq!(
            wait(Some(600_001), STOP_WAIT).unwrap_err().kind(),
            "invalid_input"
        );
    }
}
