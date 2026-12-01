//! Experimental resident sessions. The existing one-shot provider adapters stay independent.

mod claude;
mod codex;
mod items;
mod launch;
mod policy;

use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};

pub(crate) use items::ReadError as ItemReadError;
pub use items::{PushQueue, SessionItems};
pub(crate) use launch::Launch;

use crate::{
    Access,
    result::{
        CliProvenance, ConfiguredSettings, ErrorKind, ReportedSettings, RequestedSettings,
        RunError, RunResult,
    },
    types::{Effort, Provider},
};

const MAX_EVENTS: usize = 256;
const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// Configuration accepted by the legacy RPC session adapter.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct OpenOptions {
    /// Native CLI to launch.
    pub provider: Provider,
    /// Model name or alias to pass to the provider.
    pub model: Option<String>,
    /// Reasoning effort requested from the provider.
    pub effort: Option<Effort>,
    /// Working directory. None uses the caller's current directory.
    pub cwd: Option<PathBuf>,
    /// Override the native executable, primarily for local testing.
    pub binary: Option<PathBuf>,
    /// Native provider session/thread ID, not a Due session handle.
    pub resume: Option<String>,
    /// Request that the provider avoid persisting session history.
    #[serde(default)]
    pub ephemeral: bool,
    /// Queue session items for the selected transport to stream.
    #[serde(default)]
    pub stream: bool,
    /// Per-turn deadline, such as "5m". Omitted means no deadline.
    pub timeout: Option<String>,
    /// Audited provider options, applied once to the resident native process.
    #[serde(default)]
    pub native_args: Vec<String>,
}

impl OpenOptions {
    /// Options for a session with native defaults. A `cwd` of `None` uses the current directory.
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            model: None,
            effort: None,
            cwd: None,
            binary: None,
            resume: None,
            ephemeral: false,
            stream: false,
            timeout: None,
            native_args: Vec::new(),
        }
    }

    /// Parse the optional turn deadline, returning an error if the duration is invalid.
    pub fn timeout_duration(&self) -> Result<Option<Duration>, String> {
        self.timeout
            .as_deref()
            .map(crate::types::parse_timeout)
            .transpose()
    }

    pub(crate) fn validate(&mut self, access: Option<Access>) -> Result<(), String> {
        self.timeout_duration()?;
        policy::validate_native_args(self.provider, &self.native_args, access)?;
        crate::types::validate_model(self.model.as_deref())?;
        if self
            .resume
            .as_ref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err("resume must not be empty".into());
        }
        if let Some(resume) = &self.resume {
            crate::types::validate_native_id(resume)?;
        }
        if self.resume.is_some() && self.ephemeral {
            return Err("resume conflicts with ephemeral".into());
        }
        let cwd = self
            .cwd
            .clone()
            .unwrap_or(std::env::current_dir().map_err(|e| e.to_string())?);
        let cwd = cwd
            .canonicalize()
            .map_err(|e| format!("invalid cwd: {e}"))?;
        if !cwd.is_dir() {
            return Err("cwd must be a directory".into());
        }
        self.cwd = Some(cwd);
        Ok(())
    }
}

struct Turn {
    id: String,
    started: Instant,
    result: Option<Arc<RunResult>>,
    reported: ReportedSettings,
    events: VecDeque<(u64, Value, usize)>,
    bytes: usize,
    cursor: u64,
    dropped: u64,
    last_dropped: u64,
    interactions: BTreeMap<String, PendingInteraction>,
}

pub(crate) struct PendingInteraction {
    pub cursor: u64,
    pub request: Value,
}

struct State {
    provider: Provider,
    requested: RequestedSettings,
    /// Latest provider configuration for the session, given to turns that
    /// observe none of their own.
    configured: ConfiguredSettings,
    /// Native session the carried configuration belongs to.
    configured_session: Option<String>,
    /// CLI version of the resident Codex worker, observed at initialization.
    cli: CliProvenance,
    native_session_id: Option<String>,
    failure: Option<String>,
    turn: Option<Turn>,
}

#[derive(Clone)]
pub struct EventSink {
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    revision: Arc<AtomicU64>,
    items: Arc<SessionItems>,
}

impl EventSink {
    fn new(provider: Provider, id: String, push: Option<Arc<PushQueue>>) -> Self {
        Self::with_items(provider, Arc::new(SessionItems::new(id, push)))
    }

    fn with_items(provider: Provider, items: Arc<SessionItems>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                provider,
                requested: RequestedSettings::default(),
                configured: ConfiguredSettings::default(),
                configured_session: None,
                cli: CliProvenance::default(),
                native_session_id: None,
                failure: None,
                turn: None,
            })),
            changed: Arc::new(Notify::new()),
            revision: Arc::new(AtomicU64::new(0)),
            items,
        }
    }

    fn notify(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        self.changed.notify_waiters();
    }

    fn interaction_current(&self, turn_id: &str, request_id: &str, cursor: u64) -> bool {
        let state = self.state.lock().unwrap();
        state
            .turn
            .as_ref()
            .filter(|turn| turn.id == turn_id && turn.result.is_none())
            .and_then(|turn| turn.interactions.get(request_id))
            .is_some_and(|pending| pending.cursor == cursor)
    }

    /// Preserve a provider payload independently of the latest-turn event window.
    pub fn item(&self, kind: &str, data: Value, turn_id: Option<&str>) {
        self.items.record(kind, data, turn_id);
    }

    pub fn event(&self, value: Value) {
        let mut state = self.state.lock().unwrap();
        let Some(turn) = state.turn.as_mut() else {
            return;
        };
        if turn.result.is_some() {
            return;
        }
        turn.cursor += 1;
        let bytes = value.to_string().len();
        if bytes > MAX_EVENT_BYTES {
            turn.dropped += 1;
            turn.last_dropped = turn.cursor;
        } else {
            while turn.events.len() >= MAX_EVENTS || turn.bytes + bytes > MAX_EVENT_BYTES {
                if let Some((cursor, _, bytes)) = turn.events.pop_front() {
                    turn.bytes -= bytes;
                    turn.dropped += 1;
                    turn.last_dropped = turn.last_dropped.max(cursor);
                }
            }
            turn.bytes += bytes;
            turn.events.push_back((turn.cursor, value, bytes));
        }
        drop(state);
        self.notify();
    }

    pub fn native_session(&self, id: String) {
        let mut state = self.state.lock().unwrap();
        // Configuration carried from another native session does not apply.
        if state
            .configured_session
            .as_ref()
            .is_some_and(|owner| owner != &id)
        {
            state.configured = ConfiguredSettings::default();
            state.configured_session = None;
        }
        state.native_session_id = Some(id);
        drop(state);
        self.notify();
    }

    /// Record provider configuration that applies to the current native
    /// session's turns.
    pub fn configured(&self, configured: ConfiguredSettings) {
        if !configured.is_empty() {
            let mut state = self.state.lock().unwrap();
            state.configured_session = state.native_session_id.clone();
            state.configured = configured;
        }
    }

    fn cli(&self, cli: CliProvenance) {
        self.state.lock().unwrap().cli = cli;
    }

    /// Record the effort of a `turn/start` request Codex accepted. It
    /// replaces the thread's effort for this and later turns.
    pub fn accepted_effort(&self, effort: &str) {
        let model = self.state.lock().unwrap().configured.model.clone();
        self.configured(ConfiguredSettings::new(
            crate::result::ConfiguredSource::CodexThread,
            model.as_deref(),
            Some(effort),
        ));
    }

    fn claude_provenance(&self, turn_id: &str, event: &Value) {
        let mut state = self.state.lock().unwrap();
        if let Some(turn) = state
            .turn
            .as_mut()
            .filter(|turn| turn.id == turn_id && turn.result.is_none())
        {
            crate::provenance::claude_message(&mut turn.reported, event);
        }
    }

    pub fn interaction(&self, request_id: String, request: Value) {
        let mut state = self.state.lock().unwrap();
        if let Some(turn) = state.turn.as_mut().filter(|t| t.result.is_none())
            && let Some(cursor) = self.items.record_with_cursor(
                "interaction",
                json!({"request_id":request_id,"request":request}),
                Some(&turn.id),
            )
        {
            turn.interactions
                .insert(request_id, PendingInteraction { cursor, request });
        }
        drop(state);
        self.notify();
    }

    pub fn resolved(&self, request_id: &str) {
        self.resolved_generation(request_id, None);
    }

    fn resolved_generation(&self, request_id: &str, cursor: Option<u64>) {
        if let Some(turn) = self.state.lock().unwrap().turn.as_mut()
            && turn
                .interactions
                .get(request_id)
                .is_some_and(|pending| cursor.is_none_or(|cursor| cursor == pending.cursor))
        {
            turn.interactions.remove(request_id);
            self.item(
                "interaction_resolved",
                json!({"request_id":request_id}),
                Some(&turn.id),
            );
        }
        self.notify();
    }

    pub fn finished(&self, mut result: RunResult) {
        let mut state = self.state.lock().unwrap();
        if let (Some(id), Some(turn)) = (&result.run_id, &state.turn)
            && id != &turn.id
        {
            return;
        }
        if let Some(id) = &result.session_id {
            state.native_session_id = Some(id.clone());
        } else {
            result.session_id = state.native_session_id.clone();
        }
        result.provenance.requested = Some(state.requested.clone());
        if state.provider == Provider::Codex {
            result.provenance.cli = state.cli.clone();
        }
        if result.provenance.configured.is_empty() {
            result.provenance.configured = state.configured.clone();
        } else {
            state.configured = result.provenance.configured.clone();
            state.configured_session = result.session_id.clone();
        }
        if let Some(turn) = state.turn.as_mut().filter(|t| t.result.is_none()) {
            // Preserve observations even on adapter/transport failures. begin()
            // gives every turn a fresh accumulator, including reused sessions.
            let mut reported = std::mem::take(&mut turn.reported);
            reported.merge(result.provenance.reported);
            result.provenance.reported = reported;
            result.run_id = Some(turn.id.clone());
            result.duration_ms = turn
                .started
                .elapsed()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX);
            turn.result = Some(Arc::new(result));
            turn.interactions.clear();
            self.item(
                "turn_finished",
                serde_json::to_value(turn.result.as_deref().unwrap()).expect("serializable result"),
                Some(&turn.id),
            );
        }
        drop(state);
        self.notify();
    }

    pub fn failed(&self, message: String) {
        let provider = {
            let mut state = self.state.lock().unwrap();
            if state.failure.is_none() {
                self.item("session_failed", json!({"message":message}), None);
                state.failure = Some(message.clone());
            }
            state.provider
        };
        self.finished(RunResult::new(provider).fail(RunError::protocol(message)));
        self.notify();
    }

    fn closed(&self, outcome: Result<(), CloseError>) -> Result<Value, CloseError> {
        let error = outcome.as_ref().err().map(ToString::to_string);
        if let Some(error) = &error {
            self.failed(error.clone());
        } else {
            let provider = self.state.lock().unwrap().provider;
            // Backends normally finish an active turn themselves during cleanup.
            self.finished(RunResult::new(provider).fail(RunError::new(
                ErrorKind::Cancelled,
                "Session closed during turn",
            )));
        }
        let (native_session_id, session_error) = {
            let state = self.state.lock().unwrap();
            (state.native_session_id.clone(), state.failure.clone())
        };
        self.item(
            "session_closed",
            json!({
                "error":error,
                "session_error":session_error,
                "native_session_id":native_session_id,
            }),
            None,
        );
        outcome?;
        Ok(json!({
            "closed":true,
            "native_session_id":native_session_id,
            "session_error":session_error,
        }))
    }

    fn begin(&self) -> Result<String, String> {
        self.begin_with_id(uuid::Uuid::new_v4().to_string())
    }

    fn begin_with_id(&self, id: String) -> Result<String, String> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = &state.failure {
            return Err(format!("session is unavailable: {error}"));
        }
        if state.turn.as_ref().is_some_and(|t| t.result.is_none()) {
            return Err("a turn is already running; read or interrupt it first".into());
        }
        state.turn = Some(Turn {
            id: id.clone(),
            started: Instant::now(),
            result: None,
            reported: ReportedSettings::default(),
            events: VecDeque::new(),
            bytes: 0,
            cursor: 0,
            dropped: 0,
            last_dropped: 0,
            interactions: BTreeMap::new(),
        });
        drop(state);
        self.notify();
        Ok(id)
    }

    fn snapshot(&self, turn_id: &str, after: u64) -> Result<Value, String> {
        let state = self.state.lock().unwrap();
        let turn = state
            .turn
            .as_ref()
            .filter(|t| t.id == turn_id)
            .ok_or("unknown turn; only the latest turn is retained")?;
        if after > turn.cursor {
            return Err("after exceeds this turn's event cursor".into());
        }
        Ok(json!({
            "turn_id": turn.id,
            "native_session_id": state.native_session_id,
            "state": if turn.result.is_some() { "finished" } else if !turn.interactions.is_empty() { "awaiting_input" } else { "running" },
            "cursor": turn.cursor,
            "events": turn.events.iter().filter(|(seq, _, _)| *seq > after)
                .map(|(seq, event, _)| json!({"cursor":seq,"event":event})).collect::<Vec<_>>(),
            "events_lost": after < turn.last_dropped,
            "dropped_events": turn.dropped,
            "interactions": turn.interactions.iter().map(|(id, request)| json!({"request_id":id,"request":request.request})).collect::<Vec<_>>(),
            "result": turn.result.as_deref(),
            "session_error": state.failure,
        }))
    }
}

type InterruptAnswer = oneshot::Receiver<Result<(), String>>;

/// Resident cleanup distinguishes a reaped provider from a failed wait or owner.
#[derive(Debug, Clone)]
pub(crate) enum CloseError {
    AbnormalExit(String),
    Unconfirmed(String),
}

impl std::fmt::Display for CloseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AbnormalExit(message) | Self::Unconfirmed(message) => f.write_str(message),
        }
    }
}

enum Backend {
    Claude(claude::Backend),
    Codex(codex::Backend),
}

impl Backend {
    async fn open(
        options: &OpenOptions,
        sink: EventSink,
        fork_source: Option<&str>,
        launch: &mut Launch,
    ) -> Result<Self, String> {
        match options.provider {
            Provider::Claude => claude::Backend::open(options, sink, fork_source, launch)
                .await
                .map(Self::Claude),
            Provider::Codex => codex::Backend::open(options, sink, fork_source, launch)
                .await
                .map(Self::Codex),
        }
    }
    async fn start(&mut self, id: String, prompt: String) -> Result<(), String> {
        match self {
            Self::Claude(b) => b.start(id, prompt).await,
            Self::Codex(b) => b.start(id, prompt).await,
        }
    }
    fn enqueue_interrupt(&self, turn_id: &str) -> Result<InterruptAnswer, String> {
        match self {
            Self::Claude(b) => b.enqueue_interrupt(turn_id),
            Self::Codex(b) => b.enqueue_interrupt(turn_id),
        }
    }
    async fn reply(
        &mut self,
        id: &str,
        value: Value,
        expected: Option<(String, u64)>,
    ) -> Result<(), String> {
        match self {
            Self::Claude(b) => b.reply(id, value, expected).await,
            Self::Codex(b) => b.reply(id, value, expected).await,
        }
    }
    async fn close(self) -> Result<(), CloseError> {
        match self {
            Self::Claude(b) => b.close().await,
            Self::Codex(b) => b.close().await,
        }
    }
}

struct Session {
    id: String,
    sink: EventSink,
    backend: Backend,
}

struct ReadSession {
    id: String,
    sink: EventSink,
}

/// Owns the single native session used by the legacy RPC adapter.
#[derive(Default)]
pub struct Manager {
    journal: Option<Arc<SessionItems>>,
    session: AsyncMutex<Option<Session>>,
    // Readers must not queue behind provider controls or native cleanup.
    read_session: Mutex<Option<ReadSession>>,
    stopping: AtomicBool,
    /// Queue of notifications for RPC clients that request streaming.
    pub push: Arc<PushQueue>,
}

impl Manager {
    pub(crate) fn with_items(items: Arc<SessionItems>) -> Self {
        Self {
            journal: Some(items),
            ..Self::default()
        }
    }

    /// Open a native session and return its identifiers and resolved options.
    /// Fails on invalid options, an occupied or closing manager, or native startup failure.
    pub async fn open(&self, mut options: OpenOptions) -> Result<Value, RunError> {
        let depth = crate::environment::WorkerDepth::from_lookup(|name| std::env::var_os(name));
        depth.check()?;
        options.validate(None).map_err(RunError::invalid)?;
        self.open_with_fork(options, None, &mut Launch::inherited(depth.child()))
            .await
    }

    pub(crate) async fn open_with_fork(
        &self,
        options: OpenOptions,
        fork_source: Option<&str>,
        launch: &mut Launch,
    ) -> Result<Value, RunError> {
        let mut slot = self.session.lock().await;
        if self.stopping.load(Ordering::Acquire) {
            return Err(RunError::new(
                ErrorKind::Cancelled,
                "server is shutting down",
            ));
        }
        if slot.is_some() {
            return Err(RunError::new(
                ErrorKind::SessionBusy,
                "close the current session before opening another",
            ));
        }
        let cwd = options.cwd.as_deref().expect("validated cwd");
        if !cwd.is_dir() || cwd.canonicalize().ok().as_deref() != Some(cwd) {
            return Err(RunError::invalid(
                "worker directory changed before native startup",
            ));
        }
        let id = self
            .journal
            .as_ref()
            .map(|items| items.id().to_owned())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let sink = match &self.journal {
            Some(items) => EventSink::with_items(options.provider, Arc::clone(items)),
            None => EventSink::new(
                options.provider,
                id.clone(),
                options.stream.then(|| self.push.clone()),
            ),
        };
        sink.state.lock().unwrap().requested =
            RequestedSettings::new(options.model.as_deref(), options.effort);
        let backend = match Backend::open(&options, sink.clone(), fork_source, launch).await {
            Ok(backend) => backend,
            Err(error) => {
                sink.failed(error.clone());
                return Err(RunError::new(ErrorKind::Provider, error));
            }
        };
        let mut response = json!({
            "session_id": id, "provider": options.provider,
            "native_session_id": sink.state.lock().unwrap().native_session_id,
            "capabilities": {"multi_turn":true,"interrupt":true,"interaction_reply":true,"steer":false,"session_read":true,"session_stream":options.stream},
            "stream": {"enabled":options.stream},
            "resolved_options": {
                "provider":options.provider, "model":options.model,
                "effort":options.effort.map(|effort| effort.as_str()),
                "cwd":options.cwd, "binary":options.binary, "resume":options.resume,
                "ephemeral":options.ephemeral, "stream":options.stream,
                "timeout":options.timeout, "native_args":options.native_args,
            },
        });
        if let Some(source) = fork_source {
            response["resolved_options"]["fork_source"] = json!(source);
        }
        sink.item("session_opened", response.clone(), None);
        *self.read_session.lock().unwrap() = Some(ReadSession {
            id: id.clone(),
            sink: sink.clone(),
        });
        *slot = Some(Session { id, sink, backend });
        Ok(response)
    }

    /// Submit a prompt and return the session and turn identifiers.
    /// Fails if the prompt is empty, the session cannot accept a turn, or submission fails.
    pub async fn start(&self, session_id: &str, prompt: String) -> Result<Value, String> {
        self.start_with_id(session_id, prompt, None).await
    }

    pub(crate) async fn start_with_id(
        &self,
        session_id: &str,
        prompt: String,
        id: Option<String>,
    ) -> Result<Value, String> {
        if prompt.trim().is_empty() {
            return Err("prompt must not be empty".into());
        }
        let mut slot = self.session.lock().await;
        if self.stopping.load(Ordering::Acquire) {
            return Err("server is shutting down".into());
        }
        let session = Self::session(&mut slot, session_id)?;
        let id = match id {
            Some(id) => session.sink.begin_with_id(id)?,
            None => session.sink.begin()?,
        };
        session
            .sink
            .item("turn_started", json!({"prompt":prompt}), Some(&id));
        if let Err(error) = session.backend.start(id.clone(), prompt).await {
            session.sink.failed(error.clone());
            return Err(error);
        }
        Ok(json!({"turn_id":id,"session_id":session_id}))
    }

    /// Return a turn snapshot after a cursor, optionally waiting for activity.
    /// Fails for an unknown session or turn, an invalid cursor, or a wait over 10 seconds.
    pub async fn read(
        &self,
        session_id: &str,
        turn_id: &str,
        after: u64,
        wait_ms: u64,
    ) -> Result<Value, String> {
        if wait_ms > 10_000 {
            return Err("wait_ms must be at most 10000".into());
        }
        let sink = self.read_sink(session_id)?;
        let notified = sink.changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let snapshot = sink.snapshot(turn_id, after)?;
        if wait_ms != 0 && snapshot["state"] == "running" && snapshot["cursor"] == after {
            let _ = tokio::time::timeout(Duration::from_millis(wait_ms), notified).await;
            sink.snapshot(turn_id, after)
        } else {
            Ok(snapshot)
        }
    }

    pub(crate) async fn observe(
        &self,
        session_id: &str,
        turn_id: &str,
        after: Option<u64>,
    ) -> Result<(Value, u64), String> {
        let sink = self.read_sink(session_id)?;
        loop {
            let changed = sink.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let revision = sink.revision.load(Ordering::Acquire);
            let snapshot = sink.snapshot(turn_id, 0)?;
            if after != Some(revision)
                || snapshot["state"] == "finished"
                || snapshot["session_error"].is_string()
            {
                return Ok((snapshot, revision));
            }
            changed.await;
        }
    }

    pub(crate) fn validate_response(provider: Provider, value: &Value) -> Result<(), String> {
        if !value.is_object() {
            return Err("native response must be a JSON object".into());
        }
        match provider {
            Provider::Claude => claude::validate_response(value),
            Provider::Codex => Ok(()),
        }
    }

    pub(crate) fn result(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Option<Arc<RunResult>>, String> {
        let sink = self.read_sink(session_id)?;
        let state = sink.state.lock().unwrap();
        let turn = state
            .turn
            .as_ref()
            .filter(|turn| turn.id == turn_id)
            .ok_or("unknown turn")?;
        Ok(turn.result.clone())
    }

    pub(crate) fn interactions(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Vec<(String, u64, Value)>, String> {
        let sink = self.read_sink(session_id)?;
        let state = sink.state.lock().unwrap();
        let turn = state
            .turn
            .as_ref()
            .filter(|turn| turn.id == turn_id)
            .ok_or("unknown turn")?;
        if turn.result.is_some() {
            return Ok(Vec::new());
        }
        Ok(turn
            .interactions
            .iter()
            .map(|(id, pending)| (id.clone(), pending.cursor, pending.request.clone()))
            .collect())
    }

    pub(crate) fn failure(&self, session_id: &str) -> Result<Option<String>, String> {
        let sink = self.read_sink(session_id)?;
        let failure = sink.state.lock().unwrap().failure.clone();
        Ok(failure)
    }

    pub(crate) async fn wait_result(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<Arc<RunResult>, String> {
        let sink = self.read_sink(session_id)?;
        loop {
            let changed = sink.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = sink.state.lock().unwrap();
                let turn = state
                    .turn
                    .as_ref()
                    .filter(|turn| turn.id == turn_id)
                    .ok_or("unknown turn")?;
                if let Some(result) = &turn.result {
                    return Ok(Arc::clone(result));
                }
                if let Some(error) = &state.failure {
                    return Err(error.clone());
                }
            }
            changed.await;
        }
    }

    /// Read one page of the session journal after an exclusive cursor.
    /// Fails for an unknown session, an unavailable cursor, or an invalid limit.
    pub async fn session_read(
        &self,
        session_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<Value, String> {
        let sink = self.read_sink(session_id)?;
        sink.items.read(after, limit)
    }

    /// Interrupt the named active turn and return its acknowledgement.
    /// Fails if the turn is unavailable or the provider cannot accept the interruption.
    pub async fn interrupt(&self, session_id: &str, turn_id: &str) -> Result<Value, String> {
        let answer = {
            let mut slot = self.session.lock().await;
            let session = Self::session(&mut slot, session_id)?;
            let snapshot = session.sink.snapshot(turn_id, 0)?;
            if snapshot["state"] == "finished" {
                return Err("turn is already finished".into());
            }
            // Enqueue without waiting for channel capacity or native acceptance.
            // The owner revalidates the immutable Due turn ID before dispatch.
            session.backend.enqueue_interrupt(turn_id)?
        };
        answer
            .await
            .map_err(|_| "Session closed during interruption".to_owned())??;
        Ok(json!({"interrupt_requested":true,"turn_id":turn_id}))
    }

    /// Submit a native response and return an acknowledgement for the request.
    /// Fails if the request is no longer pending or delivery fails.
    pub async fn reply(
        &self,
        session_id: &str,
        turn_id: &str,
        request_id: &str,
        response: Value,
    ) -> Result<Value, String> {
        self.reply_checked(session_id, turn_id, request_id, None, response)
            .await
    }

    pub(crate) async fn reply_checked(
        &self,
        session_id: &str,
        turn_id: &str,
        request_id: &str,
        cursor: Option<u64>,
        response: Value,
    ) -> Result<Value, String> {
        let mut slot = self.session.lock().await;
        if self.stopping.load(Ordering::Acquire) {
            return Err("server is shutting down".into());
        }
        let session = Self::session(&mut slot, session_id)?;
        {
            let state = session.sink.state.lock().unwrap();
            let turn = state
                .turn
                .as_ref()
                .filter(|t| t.id == turn_id && t.result.is_none())
                .ok_or("unknown or finished turn")?;
            let pending = turn
                .interactions
                .get(request_id)
                .ok_or("unknown or resolved interaction")?;
            if cursor.is_some_and(|cursor| cursor != pending.cursor) {
                return Err("interaction is no longer current".into());
            }
        }
        session
            .backend
            .reply(
                request_id,
                response,
                cursor.map(|cursor| (turn_id.to_owned(), cursor)),
            )
            .await?;
        Ok(json!({"replied":true,"request_id":request_id}))
    }

    /// Close the current session and return a closure report.
    /// Fails for an unknown explicit session ID or an unsuccessful native close.
    pub async fn close(&self, session_id: Option<&str>) -> Result<Value, String> {
        self.close_with_status(session_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn close_with_status(&self, session_id: Option<&str>) -> Result<Value, CloseError> {
        let mut slot = self.session.lock().await;
        if let Some(id) = session_id {
            Self::session(&mut slot, id).map_err(CloseError::Unconfirmed)?;
        }
        let Some(session) = slot.take() else {
            return Ok(json!({"closed":true}));
        };
        let outcome = session.backend.close().await;
        let response = session.sink.closed(outcome);
        *self.read_session.lock().unwrap() = None;
        response
    }

    /// Refuse further work and return the session closure report or a native close error.
    pub async fn shutdown(&self) -> Result<Value, String> {
        self.shutdown_with_status()
            .await
            .map_err(|error| error.to_string())
    }

    pub(crate) async fn shutdown_with_status(&self) -> Result<Value, CloseError> {
        // EOF must reject queued opens before waiting for any current operation.
        self.stopping.store(true, Ordering::Release);
        self.close_with_status(None).await
    }

    fn session<'a>(slot: &'a mut Option<Session>, id: &str) -> Result<&'a mut Session, String> {
        slot.as_mut()
            .filter(|s| s.id == id)
            .ok_or_else(|| "unknown session handle".into())
    }

    fn read_sink(&self, id: &str) -> Result<EventSink, String> {
        self.read_session
            .lock()
            .unwrap()
            .as_ref()
            .filter(|session| session.id == id)
            .map(|session| session.sink.clone())
            .ok_or_else(|| "unknown session handle".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_is_turn_local_and_retained_on_transport_failure() {
        let sink = EventSink::new(Provider::Claude, "session".into(), None);
        sink.state.lock().unwrap().requested =
            RequestedSettings::new(Some("alias"), Some(Effort::High));
        let first = sink.begin().unwrap();
        let event = json!({"type":"assistant", "message":{
            "role":"assistant", "model":"native-first", "unknown":42
        }});
        sink.claude_provenance(&first, &event);
        sink.native_session("native-id".into());
        sink.finished(RunResult::new(Provider::Claude).fail(RunError::protocol("transport lost")));
        let snapshot = sink.snapshot(&first, 0).unwrap();
        assert_eq!(snapshot["result"]["status"], "failed");
        assert_eq!(snapshot["result"]["session_id"], "native-id");
        assert_eq!(
            snapshot["result"]["provenance"],
            json!({
                "requested":{"model":"alias", "effort":"high"},
                "reported":{"models":["native-first"], "effort":null, "truncated":false},
                "configured":{"model":null, "effort":null, "source":null},
                "cli":{"version":null, "source":null}
            })
        );
        let second = sink.begin().unwrap();
        sink.claude_provenance(&first, &event);
        sink.finished(RunResult::new(Provider::Claude));
        let snapshot = sink.snapshot(&second, 0).unwrap();
        assert_eq!(
            snapshot["result"]["provenance"]["reported"]["models"],
            json!([])
        );
        assert_eq!(
            snapshot["result"]["provenance"]["requested"]["model"],
            "alias"
        );
    }

    #[test]
    fn configured_settings_carry_across_turns_until_a_turn_reports_its_own() {
        use crate::result::ConfiguredSource;
        let sink = EventSink::new(Provider::Codex, "session".into(), None);
        let configured = |turn: &str| {
            sink.snapshot(turn, 0).unwrap()["result"]["provenance"]["configured"].clone()
        };
        // A thread response that names nothing leaves the session unconfigured.
        sink.configured(crate::provenance::codex_thread(&json!({})));
        let first = sink.begin().unwrap();
        sink.finished(RunResult::new(Provider::Codex));
        assert_eq!(
            configured(&first),
            json!({"model":null, "effort":null, "source":null})
        );
        sink.native_session("thread".into());
        sink.configured(crate::provenance::codex_thread(
            &json!({"model":"gpt-6.2-astra", "reasoningEffort":"medium"}),
        ));
        // A turn/start that Codex rejected sent its effort to no turn.
        let rejected = sink.begin().unwrap();
        sink.finished(
            RunResult::new(Provider::Codex).fail(RunError::new(ErrorKind::Provider, "rejected")),
        );
        assert_eq!(
            configured(&rejected),
            json!({"model":"gpt-6.2-astra", "effort":"medium", "source":"codex_thread"})
        );
        let second = sink.begin().unwrap();
        sink.accepted_effort("high");
        sink.finished(RunResult::new(Provider::Codex).fail(RunError::protocol("transport lost")));
        assert_eq!(
            configured(&second),
            json!({"model":"gpt-6.2-astra", "effort":"high", "source":"codex_thread"})
        );
        // The same thread keeps its configuration.
        sink.native_session("thread".into());
        // A turn's own configuration replaces the session's for later turns.
        let third = sink.begin().unwrap();
        let mut own = RunResult::new(Provider::Codex);
        own.provenance.configured =
            ConfiguredSettings::new(ConfiguredSource::ClaudeInit, Some("turn-model"), None);
        sink.finished(own);
        assert_eq!(configured(&third)["model"], "turn-model");
        let fourth = sink.begin().unwrap();
        sink.finished(RunResult::new(Provider::Codex));
        assert_eq!(configured(&fourth)["model"], "turn-model");
    }

    #[test]
    fn a_new_native_session_drops_the_carried_configuration() {
        use crate::result::ConfiguredSource;
        let sink = EventSink::new(Provider::Claude, "session".into(), None);
        let configured = |turn: &str| {
            sink.snapshot(turn, 0).unwrap()["result"]["provenance"]["configured"].clone()
        };
        sink.native_session("native-a".into());
        let first = sink.begin().unwrap();
        let mut own = RunResult::new(Provider::Claude);
        own.session_id = Some("native-a".into());
        own.provenance.configured =
            ConfiguredSettings::new(ConfiguredSource::ClaudeInit, Some("model-a"), None);
        sink.finished(own);
        assert_eq!(configured(&first)["model"], "model-a");
        // A root init for another native session, without a model.
        let second = sink.begin().unwrap();
        sink.native_session("native-b".into());
        let mut other = RunResult::new(Provider::Claude);
        other.session_id = Some("native-b".into());
        sink.finished(other);
        assert_eq!(
            configured(&second),
            json!({"model":null, "effort":null, "source":null})
        );
        assert_eq!(
            sink.snapshot(&second, 0).unwrap()["result"]["session_id"],
            "native-b"
        );
    }

    #[tokio::test]
    async fn readers_do_not_wait_for_the_mutation_lock() {
        let manager = Manager::default();
        let sink = EventSink::new(Provider::Claude, "session".into(), None);
        let turn = sink.begin().unwrap();
        sink.item("turn_started", json!({}), Some(&turn));
        *manager.read_session.lock().unwrap() = Some(ReadSession {
            id: "session".into(),
            sink: sink.clone(),
        });

        // Controls and cleanup hold this lock across provider awaits. Reads must
        // complete before it is released, including while close is settling.
        let _control = manager.session.lock().await;
        let read = tokio::time::timeout(
            Duration::from_millis(100),
            manager.read("session", &turn, 0, 0),
        )
        .await
        .expect("turn read queued behind a control")
        .unwrap();
        assert_eq!(read["state"], "running");
        let journal = tokio::time::timeout(
            Duration::from_millis(100),
            manager.session_read("session", 0, 10),
        )
        .await
        .expect("session read queued behind a control")
        .unwrap();
        assert_eq!(journal["items"][0]["kind"], "turn_started");

        sink.closed(Ok(())).unwrap();
        *manager.read_session.lock().unwrap() = None;
        assert_eq!(
            manager.read("session", &turn, 0, 0).await.unwrap_err(),
            "unknown session handle"
        );
        assert_eq!(
            manager.session_read("session", 0, 10).await.unwrap_err(),
            "unknown session handle"
        );
    }

    #[test]
    fn cleanup_failure_keeps_the_first_session_failure_and_native_id() {
        let sink = EventSink::new(Provider::Claude, "session".into(), None);
        sink.native_session("native".into());
        sink.failed("original provider failure".into());
        sink.failed("later provider failure".into());
        let cleanup = CloseError::Unconfirmed("cleanup failed".into());
        assert!(matches!(
            sink.closed(Err(cleanup)).unwrap_err(),
            CloseError::Unconfirmed(message) if message == "cleanup failed"
        ));
        let journal = sink.items.read(0, 10).unwrap();
        let items = journal["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "only the first failure emits an item");
        assert_eq!(items[0]["kind"], "session_failed");
        assert_eq!(items[0]["data"]["message"], "original provider failure");
        assert_eq!(items[1]["kind"], "session_closed");
        assert_eq!(items[1]["data"]["error"], "cleanup failed");
        assert_eq!(
            items[1]["data"]["session_error"],
            "original provider failure"
        );
        assert_eq!(items[1]["data"]["native_session_id"], "native");
    }

    #[test]
    fn close_fallback_cancels_an_unfinished_turn_without_failing_the_session() {
        let sink = EventSink::new(Provider::Codex, "session".into(), None);
        let turn = sink.begin().unwrap();
        let closed = sink.closed(Ok(())).unwrap();
        assert_eq!(closed["closed"], true);
        assert!(closed["session_error"].is_null());
        let snapshot = sink.snapshot(&turn, 0).unwrap();
        assert_eq!(snapshot["result"]["status"], "cancelled");
        assert_eq!(snapshot["result"]["error"]["kind"], "cancelled");
        assert!(snapshot["session_error"].is_null());
    }

    #[tokio::test]
    async fn shutdown_rejects_queued_session_creation() {
        let manager = Manager::default();
        manager.shutdown().await.unwrap();
        let mut options: OpenOptions =
            serde_json::from_value(json!({"provider":"claude", "binary":"/no-provider-needed"}))
                .unwrap();
        options.validate(None).unwrap();
        assert_eq!(
            manager
                .open_with_fork(options, None, &mut Launch::inherited(1))
                .await
                .unwrap_err()
                .message,
            "server is shutting down"
        );
    }

    #[test]
    fn bounded_events_report_loss_and_keep_terminal_result() {
        let sink = EventSink::new(Provider::Claude, "test".into(), None);
        let id = sink.begin().unwrap();
        for n in 0..300 {
            sink.event(json!({"n":n}));
        }
        let snapshot = sink.snapshot(&id, 0).unwrap();
        assert_eq!(snapshot["events"].as_array().unwrap().len(), MAX_EVENTS);
        assert_eq!(snapshot["dropped_events"], 44);
        assert_eq!(snapshot["events_lost"], true);
        sink.native_session("native".into());
        sink.finished(RunResult::new(Provider::Claude));
        let snapshot = sink.snapshot(&id, 300).unwrap();
        assert_eq!(snapshot["state"], "finished");
        assert_eq!(snapshot["result"]["session_id"], "native");
    }

    #[test]
    fn one_turn_at_a_time_and_stale_turns_are_rejected() {
        let sink = EventSink::new(Provider::Codex, "test".into(), None);
        let first = sink.begin().unwrap();
        assert!(sink.begin().is_err());
        sink.interaction("ask".into(), json!({"method":"approve"}));
        assert_eq!(sink.snapshot(&first, 0).unwrap()["state"], "awaiting_input");
        sink.finished(RunResult::new(Provider::Codex));
        assert!(
            sink.snapshot(&first, 0).unwrap()["interactions"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let second = sink.begin().unwrap();
        assert!(sink.snapshot(&first, 0).is_err());
        assert!(sink.snapshot(&second, 1).is_err());
    }

    #[test]
    fn oversized_event_gaps_and_stale_results_are_explicit() {
        let sink = EventSink::new(Provider::Claude, "test".into(), None);
        let id = sink.begin().unwrap();
        sink.event(json!({"small":1}));
        sink.event(json!({"large":"x".repeat(MAX_EVENT_BYTES)}));
        sink.event(json!({"small":2}));
        assert_eq!(sink.snapshot(&id, 0).unwrap()["events_lost"], true);
        assert_eq!(sink.snapshot(&id, 2).unwrap()["events_lost"], false);
        let mut stale = RunResult::new(Provider::Claude);
        stale.run_id = Some("previous-turn".into());
        sink.finished(stale);
        assert_eq!(sink.snapshot(&id, 3).unwrap()["state"], "running");
    }
    #[test]
    fn a_late_reply_resolution_cannot_remove_a_reissued_request() {
        let sink = EventSink::new(Provider::Claude, "test".into(), None);
        let turn = sink.begin().unwrap();
        sink.interaction("reused".into(), json!({"generation":1}));
        let old = sink
            .state
            .lock()
            .unwrap()
            .turn
            .as_ref()
            .unwrap()
            .interactions["reused"]
            .cursor;
        sink.interaction("reused".into(), json!({"generation":2}));
        let current = sink
            .state
            .lock()
            .unwrap()
            .turn
            .as_ref()
            .unwrap()
            .interactions["reused"]
            .cursor;
        assert!(!sink.interaction_current(&turn, "reused", old));
        assert!(sink.interaction_current(&turn, "reused", current));
        // Claude's permission callback can reissue between native submission
        // and the actor's resolution bookkeeping. Preserve the new generation.
        sink.resolved_generation("reused", Some(old));
        assert_eq!(
            sink.snapshot(&turn, 0).unwrap()["interactions"][0]["request"]["generation"],
            2
        );
        sink.resolved_generation("reused", Some(current));
        assert_eq!(sink.snapshot(&turn, 0).unwrap()["state"], "running");
    }
}
