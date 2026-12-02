#[path = "resources.rs"]
mod resources;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use due_core::{Engine, Limits};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};
use tower_mcp::{
    CallToolResult, McpRouter, ProtocolSupport, StdioTransport, ToolBuilder,
    extract::{Json, State},
    transport::StdioPipes,
};
use uuid::Uuid;

use crate::{
    Result,
    config::{self, Config, Patch, Settings},
    findings::{Id, Status, bounded_redaction},
    follower::{Control, History, Live},
    process,
    state::{Definition, Owner, SessionKey, Store, Target},
};

const REGISTRATION_WAIT: Duration = Duration::from_secs(2);
const MAX_FOLLOWERS: usize = 16;

struct App {
    engine: Arc<Engine>,
    config: Config,
    store: Store,
    cwd: PathBuf,
    host: Option<process::Identity>,
    live: Mutex<LiveFollowers>,
    resources: resources::Subscriptions,
}

#[derive(Default)]
struct LiveFollowers {
    closed: bool,
    followers: HashMap<Uuid, Live>,
}

#[derive(Deserialize, JsonSchema)]
struct FollowInput {
    /// Target session ID or unique prefix. Omit to follow the host session.
    session: Option<String>,
    /// Provider of the target session, either claude or codex.
    provider: Option<String>,
    #[serde(flatten)]
    patch: Patch,
}

#[derive(Deserialize, JsonSchema)]
struct FollowerId {
    /// The follower ID returned by follow.
    id: String,
}

#[derive(Deserialize, JsonSchema)]
struct Updates {
    id: String,
    /// Read after this cursor. Omit to continue from the shared read cursor.
    after: Option<usize>,
    /// Maximum findings to return, from 1 to 100. Defaults to 50.
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FindingInput {
    /// The ID of a finding, as listed in updates or in the findings index.
    id: String,
    action: FindingAction,
    /// Text to append when action is note.
    text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum FindingAction {
    Get,
    Ack,
    Dismiss,
    Resolve,
    Reopen,
    Note,
}

#[derive(Deserialize, JsonSchema)]
struct Configure {
    id: String,
    #[serde(flatten)]
    patch: Patch,
}

impl App {
    fn current(&self) -> Result<Option<Target>> {
        for ancestor in process::ancestry() {
            if let Some(target) = self.store.registered(ancestor)? {
                return Ok(Some(target));
            }
        }
        Ok(None)
    }

    fn follow(&self, input: FollowInput) -> Result<Value> {
        let current = self.current()?;
        let provider = input
            .provider
            .as_deref()
            .map(str::parse::<due_session::Provider>)
            .transpose()?;
        let target = match input.session.as_deref() {
            None => {
                let target = current.clone().ok_or(
                    "Current session is unregistered. Pass the session ID in 'session'. Find it in Due's SessionStart context or with due session list.",
                )?;
                if provider.is_some_and(|provider| provider.name() != target.key.provider.as_str())
                {
                    return Err("provider does not match the current session".into());
                }
                target
            }
            Some(id) => match current.as_ref().filter(|target| {
                target.key.id == id
                    && provider
                        .is_none_or(|provider| provider.name() == target.key.provider.as_str())
            }) {
                Some(target) => target.clone(),
                None => explicit_target(id, provider)?,
            },
        };
        let settings = self.config.defaults.clone().patched(input.patch)?;
        let owner = current
            .map(|target| Owner::Session(target.key))
            .or(self.host.map(Owner::Process));
        let id = self.start(owner, target, settings)?;
        Ok(json!({"id": id}))
    }

    fn start(&self, owner: Option<Owner>, target: Target, settings: Settings) -> Result<Uuid> {
        let mut live = self.live.lock().unwrap();
        if live.closed {
            return Err("server is shutting down".into());
        }
        if live.followers.len() >= MAX_FOLLOWERS {
            return Err("Follower limit reached. Unfollow a session first.".into());
        }
        let history = History::open(target.file())?;
        let control = self.control(&target, settings, false)?;
        let id = Uuid::new_v4();
        self.store.create(&Definition {
            id,
            owner,
            target,
            settings: control.settings.clone(),
            reviewer: control.reviewer.clone(),
            paused: false,
            error: None,
            last_review: None,
            cursor: 0,
            findings: Vec::new(),
            update_log: None,
        })?;
        live.followers.insert(
            id,
            Live::start(
                self.engine.clone(),
                self.store.clone(),
                id,
                history,
                control,
            ),
        );
        Ok(id)
    }

    fn control(&self, target: &Target, settings: Settings, paused: bool) -> Result<Control> {
        let (reviewer, timeout) = self.config.reviewer(&settings, target.key.provider)?;
        let worker = reviewer.worker(target.cwd.as_deref().unwrap_or(&self.cwd))?;
        Ok(Control {
            settings,
            reviewer,
            worker,
            timeout,
            paused,
            has_target_cwd: target.cwd.is_some(),
        })
    }

    fn followers(&self) -> Result<Value> {
        let current = self.current()?.map(|target| target.key);
        let live = self.live.lock().unwrap();
        let mut followers = Vec::new();
        for id in self.store.ids()? {
            let Some(definition) = self.store.get(id)? else {
                continue;
            };
            let worker = live.followers.get(&id);
            if !self.owns(current.as_ref(), &definition) && worker.is_none() {
                continue;
            }
            followers.push(follower_document(&definition, worker));
        }
        Ok(json!({"followers": followers}))
    }

    fn owns(&self, current: Option<&SessionKey>, definition: &Definition) -> bool {
        match definition.owner.as_ref() {
            Some(Owner::Session(owner)) => current == Some(owner),
            Some(Owner::Process(owner)) => self.host == Some(*owner),
            None => false,
        }
    }

    fn id(&self, id: &str) -> Result<Uuid> {
        let id: Uuid = id.parse().map_err(|_| "invalid follower ID")?;
        let current = self.current()?.map(|target| target.key);
        if !self.live.lock().unwrap().followers.contains_key(&id)
            && !self
                .store
                .get(id)?
                .is_some_and(|definition| self.owns(current.as_ref(), &definition))
        {
            return Err("unknown follower ID".into());
        }
        Ok(id)
    }

    fn visible_definition(&self, id: Uuid) -> Result<Option<Definition>> {
        let current = self.current()?.map(|target| target.key);
        Ok(self.store.get(id)?.filter(|definition| {
            self.live.lock().unwrap().followers.contains_key(&id)
                || self.owns(current.as_ref(), definition)
        }))
    }

    fn update(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut Definition) -> Result<Value>,
    ) -> Result<Value> {
        self.store
            .update(id, true, |definition| change(definition).map(Some))?
            .ok_or_else(|| "unknown follower ID".into())
    }

    fn updates(&self, input: Updates) -> Result<Value> {
        let id = self.id(&input.id)?;
        let limit = input.limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err("limit must be 1 to 100".into());
        }
        self.update(id, |definition| {
            let previous = definition.cursor;
            let after = input.after.unwrap_or(previous);
            if after > definition.update_count() {
                return Err("cursor is beyond the end of this follower's findings".into());
            }
            let end = definition.update_count().min(after.saturating_add(limit));
            let updates = (after..end)
                .map(|offset| {
                    let index = definition.update_index(offset);
                    let id = definition.finding_id(index);
                    let record = definition
                        .findings
                        .get(index)
                        .ok_or("invalid finding update")?;
                    Ok(json!({
                        "cursor": offset + 1,
                        "status": if offset >= previous { "new" } else { "seen" },
                        "uri": id.uri(),
                        "finding": record.document(id, &definition.target.key),
                    }))
                })
                .collect::<Result<Vec<_>>>()?;
            let cursor = after + updates.len();
            // A caller paging from its own cursor can inspect ahead without
            // accidentally acknowledging an unread gap for other callers.
            if after <= previous {
                definition.cursor = previous.max(cursor);
            }
            Ok(json!({"id": id, "cursor": cursor, "updates": updates}))
        })
    }

    fn finding(&self, input: FindingInput) -> Result<Value> {
        let id: Id = input.id.parse()?;
        if input.text.is_some() && !matches!(input.action, FindingAction::Note) {
            return Err("text is only accepted for the note action".into());
        }
        if matches!(input.action, FindingAction::Get) {
            return self
                .resource_document(resources::Uri::Finding(id))?
                .ok_or_else(|| "unknown finding ID".into());
        }
        let follower = self.id(&id.follower.to_string())?;
        self.update(follower, |definition| {
            let record = definition
                .findings
                .get_mut(id.index)
                .ok_or("unknown finding ID")?;
            let before = record.status();
            let at = crate::state::now_ms();
            match input.action {
                FindingAction::Ack => record.set_status(Status::Acked, at),
                FindingAction::Dismiss => record.set_status(Status::Dismissed, at),
                FindingAction::Resolve => record.set_status(Status::Resolved, at),
                FindingAction::Reopen => record.set_status(Status::New, at),
                FindingAction::Note => {
                    let text = input
                        .text
                        .as_deref()
                        .map(str::trim)
                        .filter(|text| !text.is_empty() && text.len() <= 4096)
                        .ok_or("note text must be nonempty and at most 4096 bytes")?;
                    record.add_note(bounded_redaction(text, 4096), at);
                }
                FindingAction::Get => unreachable!("get is read before opening a transaction"),
            }
            let document = record.document(id, &definition.target.key);
            if before != Status::New && record.status() == Status::New {
                definition.record_reopen(id.index);
            }
            Ok(document)
        })
    }

    fn review_now(&self, input: FollowerId) -> Result<Value> {
        let id = self.id(&input.id)?;
        let live = self.live.lock().unwrap();
        let follower = live
            .followers
            .get(&id)
            .filter(|worker| worker.active())
            .ok_or("Follower is inactive. Use follow to attach a new reviewer.")?;
        follower.review_now();
        Ok(json!({"id": id, "queued": true}))
    }

    fn pause(&self, input: FollowerId, paused: bool) -> Result<Value> {
        let id = self.id(&input.id)?;
        let live = self.live.lock().unwrap();
        let follower = live
            .followers
            .get(&id)
            .filter(|worker| worker.active())
            .ok_or("Follower is inactive. Use follow to attach a new reviewer.")?;
        let response = self.update(id, |definition| {
            definition.paused = paused;
            Ok(json!({"id": id, "paused": paused}))
        })?;
        follower
            .control
            .send_modify(|control| control.paused = paused);
        Ok(response)
    }

    fn configure(&self, input: Configure) -> Result<Value> {
        let id = self.id(&input.id)?;
        let live = self.live.lock().unwrap();
        let mut control = None;
        let response = self.update(id, |definition| {
            let settings = definition.settings.clone().patched(input.patch)?;
            let changed = self.control(&definition.target, settings, definition.paused)?;
            definition.settings = changed.settings.clone();
            definition.reviewer = changed.reviewer.clone();
            control = Some(changed);
            Ok(json!({"id": id, "settings": definition.settings, "reviewer": definition.reviewer}))
        })?;
        if let (Some(worker), Some(control)) = (live.followers.get(&id), control) {
            worker.control.send_replace(control);
        }
        Ok(response)
    }

    async fn unfollow(&self, input: FollowerId) -> Result<Value> {
        let id = self.id(&input.id)?;
        self.store.remove(id)?;
        let follower = self.live.lock().unwrap().followers.remove(&id);
        if let Some(follower) = follower {
            follower.stop().await?;
        }
        Ok(json!({"id": id, "removed": true}))
    }

    async fn auto_follow(&self) -> Result<()> {
        let deadline = Instant::now() + REGISTRATION_WAIT;
        loop {
            if let Some(target) = self.current()? {
                self.start(
                    Some(Owner::Session(target.key.clone())),
                    target,
                    self.config.defaults.clone(),
                )?;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn shutdown(&self) -> Result<()> {
        let followers = {
            let mut live = self.live.lock().unwrap();
            live.closed = true;
            std::mem::take(&mut live.followers)
        };
        let mut tasks = tokio::task::JoinSet::new();
        for follower in followers.into_values() {
            tasks.spawn(follower.stop());
        }
        let mut result = Ok(());
        while let Some(task) = tasks.join_next().await {
            result = result.and(task.map_err(crate::Error::from).and_then(|result| result));
        }
        result.and(self.engine.shutdown().await.map_err(Into::into))
    }
}

fn follower_document(definition: &Definition, worker: Option<&Live>) -> Value {
    let active = worker.is_some_and(Live::active);
    let state = if worker.is_some_and(Live::reviewing) {
        "reviewing"
    } else if !active || definition.paused {
        "paused"
    } else {
        "idle"
    };
    let findings = &definition.findings;
    json!({
        "id": definition.id,
        "paused": definition.paused,
        "target": definition.target,
        "state": state,
        "active": active,
        "error": definition.error,
        "last_review": definition.last_review,
        "reviewer": definition.reviewer,
        "settings": definition.settings,
        "findings": {
            "total": findings.len(),
            "new": definition.update_count().saturating_sub(definition.cursor),
            "open": findings.iter().filter(|record| record.open()).count(),
        }
    })
}

fn explicit_target(id: &str, provider: Option<due_session::Provider>) -> Result<Target> {
    let roots = due_session::Roots::from_env();
    let file = match provider {
        Some(provider) => due_session::find_by_provider(&roots, provider, id)?,
        None => due_session::find(&roots, id)?,
    };
    if !file.path.metadata()?.is_file() {
        return Err("session transcript must be a regular file".into());
    }
    let cwd = due_session::session_cwd(&file)?
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    Ok(Target {
        key: SessionKey {
            provider: file.provider.name().parse()?,
            id: file.id,
        },
        transcript_path: file.path,
        cwd,
    })
}

fn response<T: Serialize>(result: Result<T>) -> tower_mcp::Result<CallToolResult> {
    let (value, is_error) = match result {
        Ok(value) => (serde_json::to_value(value)?, false),
        Err(error) => (
            json!({"error": bounded_redaction(&error.to_string(), 4096)}),
            true,
        ),
    };
    let mut result = CallToolResult::text(value.to_string());
    result.structured_content = Some(value);
    result.is_error = is_error;
    Ok(result)
}

fn router(app: Arc<App>) -> McpRouter {
    resources::templates(McpRouter::new(), &app)
        .server_info("seguimi", env!("CARGO_PKG_VERSION"))
        .resources_list_changed(false)
        .tools_list_changed(false)
        .mcp_logging(false)
        .instructions("Attach an independent reviewer with follow. Use followers for reviewer state and updates for findings. Use finding to read or update a finding by ID.")
        .tool(ToolBuilder::new("follow").description("Follow a provider session with a resident reviewer.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<FollowInput>| async move {
                response(app.follow(input))
            }).build())
        .tool(ToolBuilder::new("followers").description("List followers, reviewer provenance, and finding counts.")
            .read_only()
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>| async move {
                response(app.followers())
            }).build())
        .tool(ToolBuilder::new("updates").description("Read a page of findings and advance the shared read cursor.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Updates>| async move {
                response(app.updates(input))
            }).build())
        .tool(ToolBuilder::new("finding").description("Read or update a finding by ID. Actions are get, ack, dismiss, resolve, reopen, and note.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<FindingInput>| async move {
                let result = app.finding(input);
                app.refresh_subscriptions();
                response(result)
            }).build())
        .tool(ToolBuilder::new("review_now").description("Queue a review outside the automatic trigger schedule. The budget and change check still apply.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<FollowerId>| async move {
                response(app.review_now(input))
            }).build())
        .tool(ToolBuilder::new("pause").description("Pause automatic reviews for a follower.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<FollowerId>| async move {
                response(app.pause(input, true))
            }).build())
        .tool(ToolBuilder::new("resume").description("Resume automatic reviews for a follower.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<FollowerId>| async move {
                response(app.pause(input, false))
            }).build())
        .tool(ToolBuilder::new("configure").description("Apply settings to one follower.")
            .extractor_handler(app.clone(), |State(app): State<Arc<App>>, Json(input): Json<Configure>| async move {
                response(app.configure(input))
            }).build())
        .tool(ToolBuilder::new("unfollow").description("Stop a follower, release its reviewer, and remove its saved findings.")
            .extractor_handler(app, |State(app): State<Arc<App>>, Json(input): Json<FollowerId>| async move {
                response(app.unfollow(input).await)
            }).build())
}

pub async fn serve() -> Result<()> {
    let signal = shutdown_signal()?;
    let config = Config::load()?;
    let auto_follow = config.auto_follow;
    let mut limits = Limits::default();
    limits.max_sessions = MAX_FOLLOWERS;
    let app = Arc::new(App {
        engine: Arc::new(Engine::new(limits)?),
        config,
        store: Store::new(config::state_dir()?),
        cwd: std::env::current_dir()?,
        host: process::host(),
        live: Mutex::default(),
        resources: resources::Subscriptions::default(),
    });
    let resource_app = app.clone();
    let mut transport = StdioTransport::new(router(app.clone()))
        .protocol_support(ProtocolSupport::stable())
        .drain_timeout(Duration::from_secs(5))
        .pipes(StdioPipes::Shared)
        .layer(tower::layer::layer_fn(move |router| {
            resources::Service::new(router, resource_app.clone())
        }));
    let auto = async {
        if auto_follow && let Err(error) = app.auto_follow().await {
            eprintln!(
                "seguimi auto-follow: {}",
                bounded_redaction(&error.to_string(), 1024)
            );
        }
        std::future::pending::<()>().await;
    };
    let result = tokio::select! {
        biased;
        () = signal => Ok(()),
        result = transport.run() => result.map_err(Into::into),
        () = auto => Ok(()),
        () = app.watch_subscriptions() => Ok(()),
    };
    result.and(app.shutdown().await)
}

#[cfg(unix)]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}
