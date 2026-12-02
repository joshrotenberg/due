#[path = "resources.rs"]
mod resources;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use due_core::{Engine, Limits};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep_until, timeout_at};
use tower_mcp::{
    CallToolResult, McpRouter, ProtocolSupport, StdioTransport, ToolBuilder,
    extract::{Json, State},
    transport::StdioPipes,
};
use uuid::Uuid;

use crate::{
    Result,
    config::{self, Config, Patch, Reviewer, Settings},
    findings::{Id, Status, bounded_redaction},
    follower::{Control, HISTORY_LIMIT, History, Live},
    process,
    state::{Definition, Lease, Owner, Registration, SessionKey, Store, Target},
};

const STARTUP_WAIT: Duration = Duration::from_secs(30);
const MAX_FOLLOWERS: usize = 16;
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

struct App {
    engine: Arc<Engine>,
    depth: u64,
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

impl LiveFollowers {
    fn admit(&self) -> Result<()> {
        if self.closed {
            return Err("server is shutting down".into());
        }
        if self
            .followers
            .values()
            .filter(|follower| follower.active())
            .count()
            >= MAX_FOLLOWERS
        {
            return Err("Follower limit reached. Unfollow a session first.".into());
        }
        Ok(())
    }
}

#[derive(Deserialize, JsonSchema)]
struct FollowInput {
    /// Target session ID or unique prefix. Omit to follow the host session.
    session: Option<String>,
    /// Provider of the target session, either claude or codex.
    provider: Option<String>,
    /// Adopt an inactive follower instead of creating a new one.
    adopt: Option<String>,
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
    fn host_registrations(&self) -> Result<Vec<Registration>> {
        self.host
            .filter(|host| process::live(*host))
            .map_or_else(|| Ok(Vec::new()), |host| self.store.registered(host))
    }

    fn registrations(&self) -> Result<Vec<Registration>> {
        // A descendant server's host belongs to the reviewer launch tree,
        // even before Due first observes the reviewer's native ID.
        if self.depth > 0 {
            return Ok(Vec::new());
        }
        let mut ordinary = Vec::new();
        for registration in self.host_registrations()? {
            if self
                .store
                .reviewer_depth(&registration.target.key)?
                .is_none()
            {
                ordinary.push(registration);
            }
        }
        Ok(ordinary)
    }

    fn target_depth(&self, key: &SessionKey, previous: u64) -> Result<u64> {
        let depth = self
            .depth
            .max(previous)
            .max(self.store.reviewer_depth(key)?.unwrap_or(0));
        if depth > self.config.max_depth {
            return Err(format!(
                "Follower depth {depth} exceeds max_depth {}. Raise max_depth or SEGUIMI_MAX_DEPTH to allow it.",
                self.config.max_depth
            ).into());
        }
        Ok(depth)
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
        if let Some(id) = input.adopt.as_deref() {
            return self
                .adopt(
                    id,
                    input.session.as_deref(),
                    provider,
                    input.patch,
                    &registrations,
                )
                .await;
        }
        let target = self
            .target(
                &registrations,
                input.session.as_deref(),
                provider,
                input
                    .patch
                    .initial_context_bytes
                    .unwrap_or(self.config.defaults.initial_context_bytes),
            )
            .await?;
        let owner = self.owner_for(&registrations, &target);
        let settings = self.config.defaults.clone().tool_patched(input.patch)?;
        let hint = if input.session.is_none() {
            self.adoption_hint(&target)?
        } else {
            None
        };
        let id = self
            .start(owner, target, settings, false)
            .await?
            .expect("explicit follow creates a follower");
        let mut result = json!({"id": id});
        if let Some(hint) = hint {
            result["hint"] = hint;
        }
        Ok(result)
    }

    fn adoption_hint(&self, target: &Target) -> Result<Option<Value>> {
        let Some(cwd) = &target.cwd else {
            return Ok(None);
        };
        let mut candidates = Vec::new();
        for id in self.store.ids()? {
            if let Some(definition) = self.store.get_readable(id)
                && definition.target.cwd.as_ref() == Some(cwd)
                && self.store.reviewer_depth(&definition.target.key)?.is_none()
                && self.store.try_lease(id)?.is_some()
            {
                candidates.push(json!({
                    "id": id,
                    "owner": definition.owner,
                    "findings": finding_counts(&definition),
                }));
            }
        }
        Ok((!candidates.is_empty()).then(|| json!({
            "message": "Inactive followers share this working directory. Use follow with adopt to take one over.",
            "followers": candidates,
        })))
    }

    async fn target(
        &self,
        registrations: &[Registration],
        session: Option<&str>,
        provider: Option<due_session::Provider>,
        initial_limit: usize,
    ) -> Result<Target> {
        let matches_provider = |target: &Target| {
            provider.is_none_or(|provider| provider.name() == target.key.provider.as_str())
        };
        let Some(id) = session else {
            let target = Self::current(registrations)?.ok_or_else(missing_registration)?;
            if !matches_provider(target) {
                return Err("provider does not match the current session".into());
            }
            return Ok(target.clone());
        };
        let host_registrations = self.host_registrations()?;
        let mut exact = host_registrations
            .iter()
            .map(|registration| &registration.target)
            .filter(|target| target.key.id == id && matches_provider(target));
        match (exact.next(), exact.next()) {
            (Some(target), None) => Ok(target.clone()),
            (Some(_), Some(_)) => {
                Err("Multiple providers match this session ID. Pass 'provider'.".into())
            }
            _ => {
                let id = id.to_owned();
                tokio::task::spawn_blocking(move || {
                    explicit_target(&id, provider, initial_limit.min(HISTORY_LIMIT))
                })
                .await?
            }
        }
    }

    fn owner_for(&self, registrations: &[Registration], target: &Target) -> Option<Owner> {
        match registrations {
            [registration] => Some(Owner::Session(registration.target.key.clone())),
            [] => self.host.map(Owner::Process),
            _ => registrations
                .iter()
                .any(|item| item.target.key == target.key)
                .then(|| Owner::Session(target.key.clone())),
        }
    }

    fn has_saved_target(&self, owner: Option<&Owner>, target: &SessionKey) -> Result<bool> {
        Ok(self.store.ids()?.into_iter().any(|id| {
            self.store
                .get_readable(id)
                .is_some_and(|item| item.owner.as_ref() == owner && item.target.key == *target)
        }))
    }

    async fn start(
        &self,
        owner: Option<Owner>,
        target: Target,
        settings: Settings,
        automatic: bool,
    ) -> Result<Option<Uuid>> {
        if automatic && self.store.reviewer_depth(&target.key)?.is_some() {
            return Ok(None);
        }
        let depth = self.target_depth(&target.key, 0)?;
        let control = self.control(&target, settings, false)?;
        let file = target.file();
        let initial_limit = control.settings.initial_context_bytes;
        let history =
            tokio::task::spawn_blocking(move || History::open(file, initial_limit)).await??;
        let _startup_lock = if automatic {
            let lock = self.store.lock_auto_follow()?;
            if self.store.reviewer_depth(&target.key)?.is_some()
                || self.has_saved_target(owner.as_ref(), &target.key)?
            {
                return Ok(None);
            }
            Some(lock)
        } else {
            None
        };
        let mut live = self.live.lock().unwrap();
        live.admit()?;
        let id = Uuid::new_v4();
        let definition = Definition {
            id,
            owner,
            depth,
            target,
            settings: control.settings.clone(),
            reviewer: control.reviewer.clone(),
            reviewer_timeout: Some(control.timeout),
            saved_session: None,
            reviewer_indexed: true,
            activated_at: Some(crate::state::now_ms()),
            transcript: None,
            attempted_rechecks: Default::default(),
            paused: false,
            error: None,
            last_review: None,
            cursor: 0,
            findings: Default::default(),
            next_finding: 0,
            update_base: 0,
            update_log: None,
        };
        let lease = self.store.create(&definition)?;
        live.followers.insert(
            id,
            Live::start(
                self.engine.clone(),
                self.store.clone(),
                &definition,
                history,
                control,
                lease,
                None,
            ),
        );
        Ok(Some(id))
    }

    fn lease(&self, id: Uuid) -> Result<Lease> {
        self.store
            .try_lease(id)?
            .ok_or_else(|| "Follower lease is held by a live server.".into())
    }

    async fn adopt(
        &self,
        id: &str,
        session: Option<&str>,
        provider: Option<due_session::Provider>,
        patch: Patch,
        registrations: &[Registration],
    ) -> Result<Value> {
        let id = id.parse().map_err(|_| "invalid follower ID")?;
        if self.store.get(id)?.is_none() {
            return Err("unknown follower ID".into());
        }
        let lease = self.lease(id)?;
        let definition = self.store.get(id)?.ok_or("unknown follower ID")?;
        let target = if session.is_some() {
            self.target(
                registrations,
                session,
                provider,
                definition.settings.initial_context_bytes,
            )
            .await?
        } else {
            Self::current(registrations)?.ok_or_else(missing_registration)?;
            if provider
                .is_some_and(|provider| provider.name() != definition.target.key.provider.as_str())
            {
                return Err("provider does not match the saved target session".into());
            }
            definition.target.clone()
        };
        let Some(owner @ Owner::Session(_)) = self.owner_for(registrations, &target) else {
            Self::current(registrations)?.ok_or_else(missing_registration)?;
            return Err("Adopting requires a registered owner session.".into());
        };
        let control = self.patch_control(&definition, &target, patch)?;
        self.activate_saved(&definition, lease, owner, target, control, false)
            .await?;
        Ok(json!({"id": id}))
    }

    async fn activate_saved(
        &self,
        definition: &Definition,
        lease: Lease,
        owner: Owner,
        target: Target,
        control: Control,
        automatic: bool,
    ) -> Result<bool> {
        let retargeted = definition.target.key != target.key;
        let depth =
            self.target_depth(&target.key, if retargeted { 0 } else { definition.depth })?;
        let checkpoint = if retargeted {
            None
        } else {
            definition.transcript.clone()
        };
        let prior_path = definition.target.transcript_path.clone();
        let (target, history) = tokio::task::spawn_blocking(move || {
            let mut target = target;
            let file = recovery_file(&target);
            target.transcript_path.clone_from(&file.path);
            let rotated = prior_path != file.path;
            let history = History::restore(file, checkpoint, retargeted, rotated)?;
            Ok::<_, crate::Error>((target, history))
        })
        .await??;
        let mut live = self.live.lock().unwrap();
        if automatic
            && (self.store.reviewer_depth(&target.key)?.is_some()
                || self.has_live_target(&live, &owner, &target.key))
        {
            return Ok(false);
        }
        live.admit()?;
        let id = definition.id;
        let restored_at = crate::state::now_ms();
        // Only replace activation fields. Hooks may have delivered findings while
        // we read the transcript.
        let updated = self.store.update(id, true, |stored| {
            stored.owner = Some(owner);
            stored.depth = depth;
            if retargeted {
                for record in stored.findings.values_mut() {
                    record.preserve_origin(&stored.target.key);
                }
                stored.transcript = None;
            }
            stored.target = target;
            stored.settings = control.settings.clone();
            if stored.reviewer != control.reviewer
                || stored.saved_session.as_ref().is_some_and(|saved| {
                    saved.cwd().is_some_and(|cwd| cwd != control.worker.cwd)
                        || saved.session_key().as_ref() == Some(&stored.target.key)
                })
            {
                stored.saved_session = None;
            }
            stored.activated_at = Some(restored_at);
            stored.reviewer = control.reviewer.clone();
            stored.reviewer_timeout = Some(control.timeout);
            stored.error = None;
            Ok(Some(()))
        })?;
        if updated.is_none() {
            return Err("unknown follower ID".into());
        }
        let updated = self.store.get(id)?.ok_or("unknown follower ID")?;
        live.followers.insert(
            id,
            Live::start(
                self.engine.clone(),
                self.store.clone(),
                &updated,
                history,
                control,
                lease,
                Some(restored_at),
            ),
        );
        Ok(true)
    }

    fn control(&self, target: &Target, settings: Settings, paused: bool) -> Result<Control> {
        let (reviewer, timeout) = self.config.reviewer(&settings, target.key.provider)?;
        self.resolved_control(target, settings, paused, reviewer, timeout)
    }

    fn saved_control(
        &self,
        definition: &Definition,
        target: &Target,
        settings: Settings,
    ) -> Result<Control> {
        self.resolved_control(
            target,
            settings,
            definition.paused,
            definition.reviewer.clone(),
            definition.reviewer_timeout.unwrap_or_else(|| {
                Duration::from_secs(u64::from(
                    definition.settings.timeout_seconds.unwrap_or(120),
                ))
            }),
        )
    }

    fn patch_control(
        &self,
        definition: &Definition,
        target: &Target,
        patch: Patch,
    ) -> Result<Control> {
        let changes_reviewer = patch.changes_reviewer();
        let settings = definition.settings.clone().tool_patched(patch)?;
        if changes_reviewer
            || matches!(settings.reviewer, Reviewer::Auto)
                && definition.target.key.provider != target.key.provider
        {
            self.control(target, settings, definition.paused)
        } else {
            self.saved_control(definition, target, settings)
        }
    }

    fn resolved_control(
        &self,
        target: &Target,
        settings: Settings,
        paused: bool,
        reviewer: config::ReviewerPlan,
        timeout: Duration,
    ) -> Result<Control> {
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
            let local = worker.is_some_and(Live::active);
            let leased_elsewhere = !local && self.store.try_lease(id)?.is_none();
            let owned = self.owns(current.as_ref(), &definition);
            let mut document = follower_document(
                &definition,
                worker.filter(|_| local || owned && !leased_elsewhere),
            );
            document["leased_elsewhere"] = json!(leased_elsewhere);
            followers.push(document);
        }
        Ok(json!({"followers": followers, "build": build_info()}))
    }

    fn owns(&self, current: Option<&SessionKey>, definition: &Definition) -> bool {
        match definition.owner.as_ref() {
            Some(Owner::Session(owner)) => current == Some(owner),
            Some(Owner::Process(owner)) => self.host == Some(*owner),
            None => false,
        }
    }

    fn active_id(&self, id: Uuid) -> Result<Uuid> {
        if self
            .live
            .lock()
            .unwrap()
            .followers
            .get(&id)
            .is_some_and(Live::active)
        {
            return Ok(id);
        }
        let definition = self.store.get(id)?.ok_or("unknown follower ID")?;
        let reason = if self.store.try_lease(id)?.is_none() {
            "leased elsewhere"
        } else if definition.owner.is_some()
            && !self.owns(self.owner_session()?.as_ref(), &definition)
        {
            "owned by another session"
        } else {
            "inactive"
        };
        Err(
            format!("Follower {id} is {reason}. Use follow with adopt when it is available.")
                .into(),
        )
    }

    fn mutation_id(&self, id: &str) -> Result<Uuid> {
        self.active_id(id.parse().map_err(|_| "invalid follower ID")?)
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
        let id = self.mutation_id(&input.id)?;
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
        let follower = self.active_id(id.follower)?;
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
                FindingAction::Reopen => record.reopen(at),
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
        let id = self.mutation_id(&input.id)?;
        let live = self.live.lock().unwrap();
        let Some(follower) = live.followers.get(&id).filter(|worker| worker.active()) else {
            return Err("Follower became inactive. Use follow with adopt to start it.".into());
        };
        follower.review_now()?;
        Ok(json!({"id": id, "queued": true}))
    }

    fn pause(&self, input: FollowerId, paused: bool) -> Result<Value> {
        let id = self.mutation_id(&input.id)?;
        let live = self.live.lock().unwrap();
        let follower = live
            .followers
            .get(&id)
            .filter(|worker| worker.active())
            .ok_or("Follower is inactive. Use follow with adopt to start it.")?;
        let response = self.update(id, |definition| {
            definition.paused = paused;
            Ok(json!({"id": id, "paused": paused}))
        })?;
        follower.set_paused(paused);
        Ok(response)
    }

    fn configure(&self, input: Configure) -> Result<Value> {
        let id = self.mutation_id(&input.id)?;
        let live = self.live.lock().unwrap();
        let mut control = None;
        let response = self.update(id, |definition| {
            let changed = self.patch_control(definition, &definition.target, input.patch)?;
            definition.settings = changed.settings.clone();
            if definition.reviewer != changed.reviewer {
                definition.saved_session = None;
            }
            definition.reviewer = changed.reviewer.clone();
            definition.reviewer_timeout = Some(changed.timeout);
            control = Some(changed);
            Ok(json!({"id": id, "settings": definition.settings, "reviewer": definition.reviewer}))
        })?;
        if let (Some(worker), Some(control)) = (live.followers.get(&id), control) {
            worker.configure(control);
        }
        Ok(response)
    }

    async fn unfollow(&self, input: FollowerId) -> Result<Value> {
        let id = self.mutation_id(&input.id)?;
        self.store.remove(id)?;
        let follower = self.live.lock().unwrap().followers.remove(&id);
        if let Some(follower) = follower {
            follower.stop().await?;
        }
        Ok(json!({"id": id, "removed": true}))
    }

    fn has_live_target(&self, live: &LiveFollowers, owner: &Owner, target: &SessionKey) -> bool {
        live.followers.iter().any(|(&id, follower)| {
            follower.active()
                && self.store.get_readable(id).is_some_and(|definition| {
                    definition.owner.as_ref() == Some(owner) && definition.target.key == *target
                })
        })
    }

    async fn startup(&self) -> Result<()> {
        let deadline = Instant::now() + STARTUP_WAIT;
        let mut delay = Duration::from_millis(50);
        let mut logged_duplicates = HashSet::new();
        loop {
            let registrations = self.registrations()?;
            let pending = match Self::current(&registrations)? {
                Some(target) => {
                    if timeout_at(deadline, self.startup_pass(target, &mut logged_duplicates))
                        .await
                        .map_err(|_| "Timed out after 30 seconds settling pending followers.")??
                    {
                        eprintln!("seguimi startup: restore and auto-follow complete");
                        return Ok(());
                    }
                    "waiting for pending followers"
                }
                None => "waiting for the nearest host's session registration",
            };
            if Instant::now() >= deadline {
                return Err(format!("Timed out after 30 seconds {pending}.").into());
            }
            eprintln!("seguimi startup: {pending}; retrying");
            sleep_until((Instant::now() + delay).min(deadline)).await;
            delay = (delay * 2).min(Duration::from_secs(1));
        }
    }

    async fn startup_pass(
        &self,
        current: &Target,
        logged_duplicates: &mut HashSet<Uuid>,
    ) -> Result<bool> {
        let owner = Owner::Session(current.key.clone());
        let mut saved: Vec<_> = self
            .store
            .ids()?
            .into_iter()
            .filter_map(|id| self.store.get_readable(id))
            .filter(|item| {
                item.owner.as_ref() == Some(&owner)
                    && (self.config.restore
                        || self.config.auto_follow && item.target.key == current.key)
            })
            .map(|item| (self.store.last_active(&item), item))
            .collect();
        saved.sort_unstable_by_key(|(at, item)| std::cmp::Reverse((*at, item.id)));

        let mut settled = true;
        let mut targets = HashSet::new();
        for (_, definition) in saved {
            let id = definition.id;
            let key = &definition.target.key;
            if self.store.reviewer_depth(key)?.is_some() {
                continue;
            }
            if !targets.insert((key.provider.as_str(), key.id.clone())) {
                if logged_duplicates.insert(id) {
                    eprintln!("seguimi startup: left older duplicate {id} inactive");
                }
                continue;
            }
            if self.has_live_target(&self.live.lock().unwrap(), &owner, key) {
                continue;
            }
            match self.restore_one(id, &owner, current, key).await {
                Ok(true) => eprintln!("seguimi startup: restored follower {id}"),
                Ok(false) => {
                    eprintln!(
                        "seguimi startup: skipped follower {id}: lease held or definition changed"
                    );
                    settled = false;
                }
                Err(error) => {
                    eprintln!(
                        "seguimi startup: skipped follower {id}: {}",
                        bounded_redaction(&error.to_string(), 1024)
                    );
                    settled = false;
                }
            }
        }
        if self.config.auto_follow
            && !targets.contains(&(current.key.provider.as_str(), current.key.id.clone()))
            && !self.has_live_target(&self.live.lock().unwrap(), &owner, &current.key)
        {
            match self
                .start(
                    Some(owner),
                    current.clone(),
                    self.config.defaults.clone(),
                    true,
                )
                .await?
            {
                Some(id) => eprintln!("seguimi startup: started auto-follow follower {id}"),
                None => {
                    eprintln!("seguimi startup: a saved auto-follow definition appeared; retrying");
                    settled = false;
                }
            }
        }
        Ok(settled)
    }

    async fn restore_one(
        &self,
        id: Uuid,
        owner: &Owner,
        current: &Target,
        key: &SessionKey,
    ) -> Result<bool> {
        let Some(lease) = self.store.try_lease(id)? else {
            return Ok(false);
        };
        let Some(definition) = self
            .store
            .get_readable(id)
            .filter(|item| item.owner.as_ref() == Some(owner) && item.target.key == *key)
        else {
            return Ok(false);
        };
        if self.store.reviewer_depth(key)?.is_some() {
            return Ok(false);
        }
        let target = if definition.target.key == current.key {
            current.clone()
        } else {
            definition.target.clone()
        };
        let control = self.saved_control(&definition, &target, definition.settings.clone())?;
        self.activate_saved(&definition, lease, owner.clone(), target, control, true)
            .await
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
    } else if worker.is_some() && definition.error.is_some()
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
    json!({
        "id": definition.id,
        "paused": definition.paused,
        "owner": definition.owner,
        "depth": definition.depth,
        "restored": worker.and_then(Live::restored_at).is_some(),
        "restored_at": worker.and_then(Live::restored_at),
        "target": definition.target,
        "state": state,
        "active": active,
        "error": definition.error,
        "last_review": definition.last_review,
        "reviewer": definition.reviewer,
        "settings": definition.settings,
        "findings": finding_counts(definition),
        "budget": worker.filter(|worker| worker.active()).map_or_else(
            || crate::follower::Budget::empty(definition.settings.reviews_per_hour),
            Live::budget,
        ),
        "build": build_info(),
    })
}

fn finding_counts(definition: &Definition) -> Value {
    let mut counts = [0; 6];
    for record in definition.findings.values() {
        counts[match record.status() {
            Status::New => 0,
            Status::Delivered => 1,
            Status::Acked => 2,
            Status::Dismissed => 3,
            Status::Resolved => 4,
            Status::Disputed => 5,
        }] += 1;
    }
    json!({
        "total": definition.findings.len(),
        "new": counts[0], "delivered": counts[1], "acked": counts[2],
        "dismissed": counts[3], "resolved": counts[4], "disputed": counts[5],
        "open": definition.findings.len() - counts[3] - counts[4],
        "unread": definition.unread_count(),
    })
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn build_commit() -> &'static str {
    option_env!("SEGUIMI_BUILD_COMMIT")
        .or(option_env!("GITHUB_SHA"))
        .filter(|commit| {
            (7..=64).contains(&commit.len()) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or("unknown")
}

fn build_info() -> Value {
    json!({"version": VERSION, "commit": build_commit()})
}

fn server_router() -> McpRouter {
    McpRouter::new()
        .server_info("seguimi", format!("{VERSION}+{}", build_commit()))
        .server_description(format!(
            "Resident session reviews. Build commit {}",
            build_commit()
        ))
}

fn missing_registration() -> crate::Error {
    "No session is registered for the nearest host. Pass the session ID in 'session'. Find it in Due's SessionStart context or with due session list.".into()
}

fn recovery_file(target: &Target) -> due_session::SessionFile {
    let file = target.file();
    let missing = file
        .path
        .metadata()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    let candidate = if missing {
        let roots = due_session::Roots::from_env();
        due_session::find_by_provider(&roots, file.provider, &file.id).ok()
    } else if file.provider == due_session::Provider::Codex
        && due_session::SessionFile::from_path(&file.path)
            .is_some_and(|named| named.provider == file.provider && named.id == file.id)
    {
        // Codex can create a newer file for a reverted thread and keep the
        // original alongside it.
        let roots = due_session::Roots::from_env();
        due_session::find_active(&roots, file.provider, &file.id).ok()
    } else {
        None
    };
    candidate
        .filter(|found| found.id == file.id && (missing || found.supersedes(&file)))
        .unwrap_or(file)
}

fn explicit_target(
    id: &str,
    provider: Option<due_session::Provider>,
    initial_limit: usize,
) -> Result<Target> {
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
            let (tail, _) = due_session::transcript_tail(&file, initial_limit)?;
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
    resources::templates(server_router(), &app)
        .resources_list_changed(false)
        .tools_list_changed(false)
        .mcp_logging(false)
        .instructions("Attach an independent reviewer with follow. Use followers for reviewer state and updates for findings. Use finding to read or update a finding by ID.")
        .tool(ToolBuilder::new("follow").description("Follow a provider session with a resident reviewer, or adopt an inactive follower.")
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
    let ancestor = crate::runtime::ancestor();
    let depth = ancestor
        .as_ref()
        .map_or(0, |parent| parent.depth.saturating_add(1))
        .max(due_core::worker_depth());
    let (state_dir, config_path) = match &ancestor {
        Some(parent) => (parent.state_dir.clone(), parent.config_path.clone()),
        None => (
            std::path::absolute(config::state_dir()?)?,
            config::config_path().map(std::path::absolute).transpose()?,
        ),
    };
    let mut config = Config::load_at(config_path.as_deref(), ancestor.is_none())?;
    if let Some(parent) = ancestor {
        config.max_depth = parent.max_depth;
    }
    let max_depth = config.max_depth;
    let _breadcrumb = crate::runtime::publish(depth, max_depth, state_dir.clone(), config_path)
        .unwrap_or_else(|error| {
            eprintln!("seguimi: could not publish server breadcrumb: {error}");
            None
        });
    let store = Store::new(state_dir);
    let _registration = store.enter_server(depth).unwrap_or_else(|error| {
        eprintln!("seguimi: server registry unavailable at depth {depth}, using breadcrumb and worker depth: {error}");
        None
    });
    if depth > max_depth {
        eprintln!(
            "seguimi: server depth {depth} exceeds max_depth {max_depth}; serving an empty MCP session"
        );
        let router = server_router();
        let mut transport = StdioTransport::new(router)
            .protocol_support(ProtocolSupport::stable())
            .pipes(StdioPipes::Shared);
        return tokio::select! {
            () = signal => Ok(()),
            result = transport.run() => result.map_err(Into::into),
        };
    }
    let restore_or_follow = config.restore || config.auto_follow;
    let mut limits = Limits::default();
    limits.max_sessions = MAX_FOLLOWERS;
    limits.settlement_timeout = Duration::from_secs(3);
    store.index_saved_followers()?;
    let due_max_depth = due_core::max_worker_depth().max(max_depth.saturating_add(1));
    let app = Arc::new(App {
        engine: Arc::new(Engine::with_depth_env(limits, move |name| match name {
            "DUE_WORKER_DEPTH" => Some(depth.to_string().into()),
            // Due compares the caller's depth strictly, and the deepest
            // allowed server still gets to start its own reviewer.
            "DUE_MAX_WORKER_DEPTH" => Some(due_max_depth.to_string().into()),
            _ => None,
        })?),
        depth,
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
        if restore_or_follow && let Err(error) = app.startup().await {
            eprintln!(
                "seguimi startup: {}",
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
