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
    follower::{Control, HISTORY_LIMIT, History, Live},
    process,
    state::{Definition, Owner, Registration, SessionKey, Store, Target},
};

const REGISTRATION_WAIT: Duration = Duration::from_secs(2);
const MAX_FOLLOWERS: usize = 16;
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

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
#[serde(deny_unknown_fields)]
struct FollowerId {
    /// The follower ID returned by follow.
    id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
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

#[derive(Debug)]
struct AmbiguousSession(Vec<Value>);

impl std::fmt::Display for AmbiguousSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Several sessions share the nearest host. Pass the session ID in 'session'. Candidates: {}",
            json!(self.0)
        )
    }
}

impl std::error::Error for AmbiguousSession {}

impl App {
    fn registrations(&self) -> Result<Vec<Registration>> {
        self.host
            .filter(|host| process::live(*host))
            .map_or_else(|| Ok(Vec::new()), |host| self.store.registered(host))
    }

    fn current(registrations: &[Registration]) -> Result<Option<&Target>> {
        match registrations {
            [] => Ok(None),
            [registration] => Ok(Some(&registration.target)),
            _ => {
                let candidates = registrations
                    .iter()
                    .map(|registration| {
                        json!({
                            "id": registration.target.key.id,
                            "provider": registration.target.key.provider,
                            "cwd": registration.target.cwd.as_ref().map(|path| bounded_redaction(&path.to_string_lossy(), 4096)),
                            "started_at": registration.started_at,
                        })
                    })
                    .collect::<Vec<_>>();
                Err(AmbiguousSession(candidates).into())
            }
        }
    }

    fn owner_session(&self) -> Result<Option<SessionKey>> {
        let registrations = self.registrations()?;
        Ok(match registrations.as_slice() {
            [item] => Some(item.target.key.clone()),
            _ => None,
        })
    }

    async fn follow(&self, input: FollowInput) -> Result<Value> {
        let registrations = self.registrations()?;
        let provider = input
            .provider
            .as_deref()
            .map(str::parse::<due_session::Provider>)
            .transpose()?;
        let matches_provider = |target: &Target| {
            provider.is_none_or(|provider| provider.name() == target.key.provider.as_str())
        };
        let current = match registrations.as_slice() {
            [registration] => Some(&registration.target),
            _ => None,
        };
        let target = match input.session {
            None => {
                let target = Self::current(&registrations)?.ok_or_else(missing_registration)?;
                if !matches_provider(target) {
                    return Err("provider does not match the current session".into());
                }
                target.clone()
            }
            Some(id) => {
                let mut exact = registrations
                    .iter()
                    .map(|registration| &registration.target)
                    .filter(|target| target.key.id == id && matches_provider(target));
                match (exact.next(), exact.next()) {
                    (Some(target), None) => target.clone(),
                    (Some(_), Some(_)) => {
                        return Err(
                            "Multiple providers match this session ID. Pass 'provider'.".into()
                        );
                    }
                    _ => {
                        tokio::task::spawn_blocking(move || explicit_target(&id, provider))
                            .await??
                    }
                }
            }
        };
        let settings = self.config.defaults.clone().patched(input.patch)?;
        let owner = current
            .map(|target| Owner::Session(target.key.clone()))
            .or_else(|| {
                if registrations.is_empty() {
                    self.host.map(Owner::Process)
                } else {
                    registrations
                        .iter()
                        .any(|item| item.target.key == target.key)
                        .then(|| Owner::Session(target.key.clone()))
                }
            });
        let id = self.start(owner, target, settings).await?;
        Ok(json!({"id": id}))
    }

    async fn start(
        &self,
        owner: Option<Owner>,
        target: Target,
        settings: Settings,
    ) -> Result<Uuid> {
        let file = target.file();
        let history = tokio::task::spawn_blocking(move || History::open(file)).await??;
        let mut live = self.live.lock().unwrap();
        if live.closed {
            return Err("server is shutting down".into());
        }
        if live
            .followers
            .values()
            .filter(|follower| follower.active())
            .count()
            >= MAX_FOLLOWERS
        {
            return Err("Follower limit reached. Unfollow a session first.".into());
        }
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
            findings: Default::default(),
            next_finding: 0,
            update_base: 0,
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
            generation: 0,
        })
    }

    fn followers(&self) -> Result<Value> {
        let current = self.owner_session()?;
        let live = self.live.lock().unwrap();
        let mut followers = Vec::new();
        for id in self.store.ids()? {
            let Some(definition) = self.store.get_readable(id) else {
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
        let current = self.owner_session()?;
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
        let current = self.owner_session()?;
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
        let mut response = None;
        self.store.update(id, true, |definition| {
            let previous = definition.cursor;
            let after = input.after.unwrap_or(previous);
            if after > definition.update_count() {
                return Err("cursor is beyond the end of this follower's findings".into());
            }
            let mut selected = HashMap::new();
            let mut cursor = definition.update_count();
            for (position, index) in definition.updates_after(after) {
                if selected.len() == limit && !selected.contains_key(&index) {
                    cursor = position - 1;
                    break;
                }
                selected.insert(index, position);
            }
            let mut selected: Vec<_> = selected.into_iter().collect();
            selected.sort_by_key(|(_, position)| *position);
            let updates = selected
                .into_iter()
                .map(|(index, position)| {
                    let id = definition.finding_id(index);
                    json!({
                        "cursor": position,
                        "status": if position > previous { "new" } else { "seen" },
                        "uri": id.uri(),
                        "finding": definition.findings[&index].document(id, &definition.target.key),
                    })
                })
                .collect::<Vec<_>>();
            if after <= previous {
                definition.cursor = previous.max(cursor);
            }
            response = Some(json!({"id": id, "cursor": cursor, "updates": updates}));
            Ok((definition.cursor != previous).then_some(()))
        })?;
        response.ok_or_else(|| "unknown follower ID".into())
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
                .get_mut(&id.index)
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
        follower.review_now()?;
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
        follower.set_paused(paused);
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
            worker.configure(control);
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
            let registrations = self.registrations()?;
            if let Some(target) = Self::current(&registrations)? {
                self.start(
                    Some(Owner::Session(target.key.clone())),
                    target.clone(),
                    self.config.defaults.clone(),
                )
                .await?;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(missing_registration());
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
        let stopping = async {
            let mut result = Ok(());
            while let Some(task) = tasks.join_next().await {
                result = result.and(task.map_err(crate::Error::from).and_then(|result| result));
            }
            result
        };
        let (workers, engine) = tokio::join!(stopping, self.engine.shutdown());
        workers.and(engine.map_err(Into::into))
    }
}

fn follower_document(definition: &Definition, worker: Option<&Live>) -> Value {
    let active = worker.is_some_and(Live::active);
    let state = if worker.is_some_and(Live::reviewing) {
        "reviewing"
    } else if definition.error.is_some()
        || active
            && definition
                .last_review
                .as_ref()
                .is_some_and(|review| review.error.is_some())
    {
        "error"
    } else if !active {
        "inactive"
    } else if definition.paused {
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
            "new": definition.unread_count(),
            "open": findings.values().filter(|record| record.open()).count(),
        }
    })
}

fn missing_registration() -> crate::Error {
    "No session is registered for the nearest host. Pass the session ID in 'session'. Find it in Due's SessionStart context or with due session list.".into()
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
    let cwd = match file.provider {
        due_session::Provider::Codex => due_session::session_cwd(&file)?.map(PathBuf::from),
        due_session::Provider::Claude => {
            let (tail, _) = due_session::transcript_tail(&file, HISTORY_LIMIT)?;
            tail.rsplit(|byte| *byte == b'\n').find_map(|line| {
                let record: Value = serde_json::from_slice(line).ok()?;
                Some(PathBuf::from(record.get("cwd")?.as_str()?))
            })
        }
    }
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
        Err(error) => {
            let mut value = json!({"error": bounded_redaction(&error.to_string(), 4096)});
            if let Some(ambiguous) = error.downcast_ref::<AmbiguousSession>() {
                value["candidates"] = json!(ambiguous.0);
            }
            (value, true)
        }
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
                response(app.follow(input).await)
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
    limits.settlement_timeout = Duration::from_secs(3);
    let store = Store::new(config::state_dir()?);
    store.index_saved_followers()?;
    let app = Arc::new(App {
        engine: Arc::new(Engine::new(limits)?),
        config,
        store,
        cwd: std::env::current_dir()?,
        host: process::host(),
        live: Mutex::default(),
        resources: resources::Subscriptions::default(),
    });
    let resource_app = app.clone();
    let mut transport = StdioTransport::new(router(app.clone()))
        .protocol_support(ProtocolSupport::stable())
        .drain_timeout(SHUTDOWN_LIMIT)
        .pipes(StdioPipes::Shared)
        .layer(tower::layer::layer_fn(move |router| {
            resources::Service::new(router, resource_app.clone())
        }));
    let handle = transport.handle();
    let auto = async {
        if auto_follow && let Err(error) = app.auto_follow().await {
            eprintln!(
                "seguimi auto-follow: {}",
                bounded_redaction(&error.to_string(), 1024)
            );
        }
        std::future::pending::<()>().await;
    };
    let cleanup = async {
        tokio::time::timeout(SHUTDOWN_LIMIT, app.shutdown())
            .await
            .map_err(|_| -> crate::Error { "worker shutdown exceeded five seconds".into() })?
    };
    let mut serving = std::pin::pin!(transport.run());
    let result = tokio::select! {
        biased;
        () = signal => Ok(()),
        result = &mut serving => result.map_err(Into::into),
        () = handle.stopping() => {
            let (transport, shutdown) = tokio::join!(tokio::time::timeout(SHUTDOWN_LIMIT, serving), cleanup);
            return transport.map_err(|_| -> crate::Error { "stdio shutdown exceeded five seconds".into() })?
                .map_err(Into::into).and(shutdown);
        }
        () = auto => Ok(()),
        () = app.watch_subscriptions() => Ok(()),
    };
    result.and(cleanup.await)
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
