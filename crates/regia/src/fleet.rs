//! Many sessions on one server.
//!
//! A [`Fleet`] is a [`Server`] plus a [`Registry`] of the agents it may
//! meet. It finds sessions from any process, selects them by name, label
//! or agent, submits one prompt to many at once and limits how many
//! sessions and turns there are. It has no workflow language: fan-out,
//! pipelines and races are ordinary futures over [`Turn`].
//!
//! Dropping a fleet stops nothing. Sessions end only through
//! [`Fleet::stop`], [`Fleet::kill`], [`Fleet::shutdown`] or the session's
//! own calls.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::join_all;
use futures_util::stream::{self, BoxStream, FuturesUnordered, StreamExt};
use tokio::sync::Semaphore;

use crate::Server;
use crate::agent::{Agent, Outcome, Status};
use crate::pane::PaneError;
use crate::server::{CONTROL_SESSION, ServerError, lock_file};
use crate::session::{
    AGENT_OPTION, AnySession, Session, SessionError, Starter, Stopped, parse_labels, unescape,
};
use crate::transport::{Cmd, TransportError};
use crate::turn::{Turn, TurnError};

/// Held while a fleet counts its sessions and starts one, so that two
/// processes cannot both take the last place.
pub(crate) const START_LOCK: &str = "start.lock";
/// How long [`Fleet::shutdown`] lets each program exit before killing it.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

type AnyAgent = Arc<dyn Any + Send + Sync>;

/// The agents a fleet knows, by name.
#[derive(Clone, Default)]
pub struct Registry {
    agents: BTreeMap<String, Entry>,
}

#[derive(Clone)]
struct Entry {
    agent: Arc<dyn Agent>,
    any: AnyAgent,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.agents.keys()).finish()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an agent. It opens sessions recorded under its name. A later
    /// agent with the same name replaces an earlier one.
    pub fn with<A: Agent>(mut self, agent: A) -> Self {
        let agent = Arc::new(agent);
        self.agents.insert(
            agent.name().to_owned(),
            Entry {
                agent: agent.clone(),
                any: agent,
            },
        );
        self
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Agent>> {
        self.agents.get(name).map(|entry| entry.agent.clone())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.agents.keys().map(String::as_str)
    }

    fn get_as<A: Agent>(&self, name: &str) -> Option<Arc<A>> {
        self.agents.get(name)?.any.clone().downcast::<A>().ok()
    }
}

/// What any process can learn about a session without capturing its
/// screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub name: String,
    /// The agent name the session was started with.
    pub agent: String,
    /// The fleet's registry has that agent.
    pub known: bool,
    pub cwd: PathBuf,
    pub labels: BTreeMap<String, String>,
    pub session_id: Option<String>,
    pub alive: bool,
    pub exit: Option<i32>,
    pub created: SystemTime,
}

/// Which sessions to act on. An empty query matches every session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    names: Option<BTreeSet<String>>,
    labels: BTreeMap<String, String>,
    agent: Option<String>,
    alive: bool,
    ready: bool,
}

impl Query {
    /// Every session.
    pub fn all() -> Self {
        Self::default()
    }

    /// Sessions with this name. Adds to earlier names.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.names.get_or_insert_default().insert(name.into());
        self
    }

    pub fn names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let set = self.names.get_or_insert_default();
        set.extend(names.into_iter().map(Into::into));
        self
    }

    /// Sessions with this label. Every label given must match.
    pub fn label(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(name.into(), value.into());
        self
    }

    /// Sessions of this agent.
    pub fn agent(mut self, name: impl Into<String>) -> Self {
        self.agent = Some(name.into());
        self
    }

    /// Sessions whose program is running.
    pub fn alive(mut self) -> Self {
        self.alive = true;
        self
    }

    /// Sessions waiting for a prompt. Checking this captures each screen.
    pub fn ready(mut self) -> Self {
        self.ready = true;
        self.alive = true;
        self
    }

    /// Whether `info` matches everything but [`Query::ready`].
    pub fn matches(&self, info: &SessionInfo) -> bool {
        self.names.as_ref().is_none_or(|n| n.contains(&info.name))
            && self.agent.as_ref().is_none_or(|a| *a == info.agent)
            && (!self.alive || info.alive)
            && self
                .labels
                .iter()
                .all(|(name, value)| info.labels.get(name) == Some(value))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FleetError {
    #[error("no session named {0:?}")]
    NotFound(String),
    #[error("session {session:?} runs agent {agent:?}, which the registry does not have")]
    UnknownAgent { session: String, agent: String },
    #[error("session {session:?} runs agent {agent:?}, not the type asked for")]
    WrongType { session: String, agent: String },
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Pane(#[from] PaneError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Server(#[from] ServerError),
}

/// One server, the agents it may meet, and limits.
#[derive(Clone)]
pub struct Fleet {
    shared: Arc<Shared>,
}

pub(crate) struct Shared {
    server: Server,
    registry: Registry,
    max_sessions: Option<usize>,
    turns: Option<Arc<Semaphore>>,
    sessions: StdMutex<HashMap<String, Cached>>,
}

#[derive(Clone)]
struct Cached {
    session: AnySession,
    agent: Option<AnyAgent>,
}

impl fmt::Debug for Fleet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fleet")
            .field("server", &self.shared.server.name())
            .field("registry", &self.shared.registry)
            .field("max_sessions", &self.shared.max_sessions)
            .finish()
    }
}

/// Settings for a [`Fleet`].
#[derive(Debug)]
pub struct FleetBuilder {
    server: Server,
    registry: Registry,
    max_sessions: Option<usize>,
    max_active_turns: Option<usize>,
}

impl FleetBuilder {
    /// At most this many sessions on the server, counted at every start
    /// by any process using a fleet with this limit.
    pub fn max_sessions(mut self, max: usize) -> Self {
        self.max_sessions = Some(max);
        self
    }

    /// At most this many turns submitted through this fleet handle and
    /// its clones running at once. A submit waits for a place. Only this
    /// process counts.
    pub fn max_active_turns(mut self, max: usize) -> Self {
        self.max_active_turns = Some(max);
        self
    }

    pub fn build(self) -> Fleet {
        Fleet {
            shared: Arc::new(Shared {
                server: self.server,
                registry: self.registry,
                max_sessions: self.max_sessions,
                turns: self.max_active_turns.map(|n| Arc::new(Semaphore::new(n))),
                sessions: StdMutex::new(HashMap::new()),
            }),
        }
    }
}

impl Fleet {
    pub fn builder(server: Server, registry: Registry) -> FleetBuilder {
        FleetBuilder {
            server,
            registry,
            max_sessions: None,
            max_active_turns: None,
        }
    }

    pub fn server(&self) -> &Server {
        &self.shared.server
    }

    pub fn registry(&self) -> &Registry {
        &self.shared.registry
    }

    /// Start building a session in this fleet. Its start counts against
    /// [`FleetBuilder::max_sessions`]. The agent need not be in the
    /// registry; this fleet handle remembers it.
    pub fn session<A: Agent>(&self, name: impl Into<String>, agent: A) -> Starter<A> {
        self.shared
            .server
            .session(name, agent)
            .in_fleet(self.shared.clone())
    }

    /// Every regia session on the server, from tmux options and pane
    /// state only.
    pub async fn list(&self) -> Result<Vec<SessionInfo>, FleetError> {
        Ok(list(&self.shared).await?)
    }

    /// A session by name, opened with the registry's agent unless this
    /// handle started it.
    pub async fn get(&self, name: &str) -> Result<AnySession, FleetError> {
        Ok(self.get_cached(name).await?.session)
    }

    /// A session by name, as `Session<A>`. Fails with
    /// [`FleetError::WrongType`] if its agent is not an `A`.
    pub async fn get_as<A: Agent>(&self, name: &str) -> Result<Session<A>, FleetError> {
        let cached = self.get_cached(name).await?;
        let agent_name = cached.session.agent().name().to_owned();
        let typed = cached
            .agent
            .and_then(|any| any.downcast::<A>().ok())
            .or_else(|| self.shared.registry.get_as::<A>(&agent_name));
        match typed {
            Some(agent) => Ok(cached.session.share(agent)),
            None => Err(FleetError::WrongType {
                session: name.to_owned(),
                agent: agent_name,
            }),
        }
    }

    /// The sessions `query` matches whose agents this fleet knows.
    pub async fn select(&self, query: &Query) -> Result<Vec<AnySession>, FleetError> {
        let mut found = Vec::new();
        for info in self.list().await? {
            if !query.matches(&info) || !self.knows(&info) {
                continue;
            }
            let session = match self.get(&info.name).await {
                Ok(session) => session,
                // Gone since the listing.
                Err(FleetError::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            if query.ready && session.status().await? != Status::Ready {
                continue;
            }
            found.push(session);
        }
        Ok(found)
    }

    /// The status of each session `query` matches.
    pub async fn status(
        &self,
        query: &Query,
    ) -> Result<Vec<(String, Result<Status, SessionError>)>, FleetError> {
        let sessions = self
            .select(&Query {
                ready: false,
                ..query.clone()
            })
            .await?;
        let statuses = join_all(sessions.iter().map(|s| s.status())).await;
        Ok(sessions
            .iter()
            .map(|s| s.name().to_owned())
            .zip(statuses)
            .collect())
    }

    /// Submit `prompt` to every session `query` matches, all at once.
    /// Some may fail while others take it: the [`Batch`] reports each.
    pub async fn submit(&self, query: &Query, prompt: &str) -> Result<Batch, FleetError> {
        let sessions = self.select(query).await?;
        let submitted = join_all(sessions.iter().map(|session| async move {
            (
                session.name().to_owned(),
                self.submit_to(session, prompt).await,
            )
        }))
        .await;
        Ok(Batch { submitted })
    }

    /// Submit to one session, within [`FleetBuilder::max_active_turns`].
    pub async fn submit_to<A: ?Sized + Agent>(
        &self,
        session: &Session<A>,
        prompt: &str,
    ) -> Result<Turn, SessionError> {
        let permit = match &self.shared.turns {
            Some(turns) => Some(
                turns
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("the turn semaphore is never closed"),
            ),
            None => None,
        };
        let turn = session.submit(prompt).await?;
        if let Some(permit) = permit {
            let watched = turn.clone();
            tokio::spawn(async move {
                let _ = watched.wait().await;
                drop(permit);
            });
        }
        Ok(turn)
    }

    /// Stop every session `query` matches. See [`Session::stop`].
    pub async fn stop(
        &self,
        query: &Query,
    ) -> Result<Vec<(String, Result<Stopped, SessionError>)>, FleetError> {
        let sessions = self.select(query).await?;
        let results = join_all(sessions.iter().map(|s| s.stop())).await;
        let mut cache = lock(&self.shared.sessions);
        Ok(sessions
            .iter()
            .zip(results)
            .map(|(session, result)| {
                cache.remove(session.name());
                (session.name().to_owned(), result)
            })
            .collect())
    }

    /// End every session `query` matches now, with its program, whether
    /// or not the registry has its agent. Returns the names of the
    /// sessions ended. A query with [`Query::ready`] matches only
    /// sessions whose agents this fleet knows.
    pub async fn kill(&self, query: &Query) -> Result<Vec<String>, FleetError> {
        let mut killed = Vec::new();
        for info in self.list().await? {
            if !query.matches(&info) {
                continue;
            }
            if query.ready {
                let ready = match self.get(&info.name).await {
                    Ok(session) => session.status().await? == Status::Ready,
                    Err(FleetError::NotFound(_) | FleetError::UnknownAgent { .. }) => false,
                    Err(error) => return Err(error),
                };
                if !ready {
                    continue;
                }
            }
            let pane = match self.shared.server.pane(&info.name).await {
                Ok(pane) => pane,
                // Gone since the listing.
                Err(PaneError::Gone) => continue,
                Err(error) => return Err(error.into()),
            };
            match pane.kill().await {
                Ok(()) | Err(PaneError::Gone) => {}
                Err(error) => return Err(error.into()),
            }
            lock(&self.shared.sessions).remove(&info.name);
            killed.push(info.name);
        }
        Ok(killed)
    }

    /// Stop every session, killing any that does not exit in a few
    /// seconds or whose agent is unknown, then kill the server.
    pub async fn shutdown(&self) -> Result<(), FleetError> {
        let infos = self.list().await?;
        join_all(infos.iter().map(|info| async move {
            if let Ok(session) = self.get(&info.name).await {
                let stopped = tokio::time::timeout(SHUTDOWN_WAIT, session.stop()).await;
                if matches!(stopped, Ok(Ok(_))) {
                    return;
                }
            }
            let _ = self
                .shared
                .server
                .command(Cmd::new("kill-session").args(["-t", &format!("={}", info.name)]))
                .await;
        }))
        .await;
        lock(&self.shared.sessions).clear();
        Ok(self.shared.server.kill().await?)
    }

    fn knows(&self, info: &SessionInfo) -> bool {
        info.known || lock(&self.shared.sessions).contains_key(&info.name)
    }

    async fn get_cached(&self, name: &str) -> Result<Cached, FleetError> {
        let server = &self.shared.server;
        let pane = server.pane(name).await.map_err(|error| match error {
            PaneError::Gone => FleetError::NotFound(name.to_owned()),
            other => other.into(),
        })?;
        let cached = lock(&self.shared.sessions).get(name).cloned();
        if let Some(cached) = cached
            && cached.session.pane_id() == pane.id()
        {
            return Ok(cached);
        }
        let agent_name = pane
            .option(AGENT_OPTION)
            .await?
            .map(|v| unescape(&v))
            .ok_or_else(|| FleetError::NotFound(name.to_owned()))?;
        let agent =
            self.shared
                .registry
                .get(&agent_name)
                .ok_or_else(|| FleetError::UnknownAgent {
                    session: name.to_owned(),
                    agent: agent_name.clone(),
                })?;
        let session = Session::open_arc(server, name, agent).await?;
        let cached = Cached {
            session,
            agent: None,
        };
        lock(&self.shared.sessions).insert(name.to_owned(), cached.clone());
        Ok(cached)
    }
}

/// The prompts a [`Fleet::submit`] sent, one entry per session.
#[derive(Debug)]
pub struct Batch {
    submitted: Vec<(String, Result<Turn, SessionError>)>,
}

/// Why one session of a batch has no outcome.
#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    #[error("the prompt was not submitted: {0}")]
    Submit(SessionError),
    #[error(transparent)]
    Turn(TurnError),
}

impl Batch {
    /// Each session's submit result, in the order the sessions were
    /// selected.
    pub fn submitted(&self) -> &[(String, Result<Turn, SessionError>)] {
        &self.submitted
    }

    /// The turns that were submitted.
    pub fn turns(&self) -> impl Iterator<Item = (&str, &Turn)> {
        self.submitted
            .iter()
            .filter_map(|(name, result)| Some((name.as_str(), result.as_ref().ok()?)))
    }

    /// Each session's outcome as it comes: failed submits first, then
    /// turns in the order they end.
    pub fn outcomes(self) -> BoxStream<'static, (String, Result<Outcome, BatchError>)> {
        let mut failed = Vec::new();
        let running = FuturesUnordered::new();
        for (name, result) in self.submitted {
            match result {
                Ok(turn) => running.push(async move {
                    let outcome = turn.wait().await.map_err(BatchError::Turn);
                    (name, outcome)
                }),
                Err(error) => failed.push((name, Err(BatchError::Submit(error)))),
            }
        }
        stream::iter(failed).chain(running).boxed()
    }

    /// Every session's outcome, in the order the sessions were selected.
    pub async fn all(self) -> Vec<(String, Result<Outcome, BatchError>)> {
        join_all(self.submitted.into_iter().map(|(name, result)| async move {
            let outcome = match result {
                Ok(turn) => turn.wait().await.map_err(BatchError::Turn),
                Err(error) => Err(BatchError::Submit(error)),
            };
            (name, outcome)
        }))
        .await
    }

    /// The first turn to end with an outcome. With `cancel_rest`, the
    /// other turns are cancelled before it returns.
    pub async fn first(self, cancel_rest: bool) -> Option<(String, Outcome)> {
        let turns: Vec<(String, Turn)> = self
            .submitted
            .into_iter()
            .filter_map(|(name, result)| Some((name, result.ok()?)))
            .collect();
        let mut running: FuturesUnordered<_> = turns
            .iter()
            .map(|(name, turn)| async move { (name.clone(), turn.wait().await) })
            .collect();
        while let Some((name, result)) = running.next().await {
            if let Ok(outcome) = result {
                drop(running);
                if cancel_rest {
                    join_all(
                        turns
                            .iter()
                            .filter(|(other, _)| *other != name)
                            .map(|(_, turn)| turn.cancel()),
                    )
                    .await;
                }
                return Some((name, outcome));
            }
        }
        None
    }
}

const LIST_FORMAT: &str = "#{session_name}|#{pane_dead}|#{pane_dead_status}|#{session_created}|#{@regia-agent}|#{@regia-labels}|#{@regia-session-id}|#{@regia-cwd}";

/// Every regia session on the server. Fields that could hold a `|` are
/// stored escaped, except the directory, which comes last.
async fn list(shared: &Shared) -> Result<Vec<SessionInfo>, TransportError> {
    let reply = shared
        .server
        .command(Cmd::new("list-sessions").args(["-F", LIST_FORMAT]))
        .await?;
    let cached = lock(&shared.sessions);
    let mut infos = Vec::new();
    for line in &reply.lines {
        let fields: Vec<&str> = line.splitn(8, '|').collect();
        let [name, dead, status, created, agent, labels, session_id, cwd] = fields[..] else {
            continue;
        };
        if name == CONTROL_SESSION || agent.is_empty() {
            continue;
        }
        let agent = unescape(agent);
        let dead = dead == "1";
        infos.push(SessionInfo {
            name: name.to_owned(),
            known: shared.registry.agents.contains_key(&agent) || cached.contains_key(name),
            agent,
            cwd: PathBuf::from(cwd),
            labels: parse_labels(labels),
            session_id: (!session_id.is_empty()).then(|| unescape(session_id)),
            alive: !dead,
            exit: if dead { status.parse().ok() } else { None },
            created: created
                .parse()
                .map_or(UNIX_EPOCH, |secs| UNIX_EPOCH + Duration::from_secs(secs)),
        });
    }
    infos.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(infos)
}

/// Held from counting the sessions until the new one exists.
pub(crate) struct Reservation {
    _lock: Option<std::fs::File>,
}

/// Check [`FleetBuilder::max_sessions`] before a start.
pub(crate) async fn reserve(shared: &Shared) -> Result<Reservation, SessionError> {
    let Some(max) = shared.max_sessions else {
        return Ok(Reservation { _lock: None });
    };
    let server = &shared.server;
    let lock = match server.state_dir() {
        Some(dir) => Some(lock_file(dir, START_LOCK, server.name()).await?),
        None => None,
    };
    let count = list(shared).await.map_err(PaneError::from)?.len();
    if count >= max {
        return Err(SessionError::Limit { max });
    }
    Ok(Reservation { _lock: lock })
}

/// Remember a session this fleet started, with its own agent.
pub(crate) fn register(shared: &Shared, session: AnySession, agent: AnyAgent) {
    lock(&shared.sessions).insert(
        session.name().to_owned(),
        Cached {
            session,
            agent: Some(agent),
        },
    );
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Shell;

    fn info(name: &str, labels: &[(&str, &str)], alive: bool) -> SessionInfo {
        SessionInfo {
            name: name.into(),
            agent: "shell".into(),
            known: true,
            cwd: "/".into(),
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            session_id: None,
            alive,
            exit: None,
            created: UNIX_EPOCH,
        }
    }

    #[test]
    fn queries_match_names_labels_agents_and_liveness() {
        let a = info("a", &[("role", "impl")], true);
        let b = info("b", &[("role", "review"), ("tier", "1")], false);
        assert!(Query::all().matches(&a) && Query::all().matches(&b));
        assert!(Query::all().name("a").matches(&a));
        assert!(!Query::all().name("a").matches(&b));
        assert!(Query::all().names(["a", "b"]).matches(&b));
        assert!(Query::all().label("role", "review").matches(&b));
        assert!(
            !Query::all()
                .label("role", "review")
                .label("tier", "2")
                .matches(&b)
        );
        assert!(!Query::all().agent("claude").matches(&a));
        assert!(Query::all().agent("shell").matches(&a));
        assert!(!Query::all().alive().matches(&b));
        assert!(!Query::all().ready().matches(&b));
    }

    #[test]
    fn the_registry_finds_agents_by_name_and_type() {
        let registry = Registry::new().with(Shell::new());
        assert_eq!(registry.names().collect::<Vec<_>>(), ["shell"]);
        assert!(registry.get("shell").is_some());
        assert!(registry.get("claude").is_none());
        assert!(registry.get_as::<Shell>("shell").is_some());
        assert!(registry.get_as::<Shell>("claude").is_none());
    }
}
