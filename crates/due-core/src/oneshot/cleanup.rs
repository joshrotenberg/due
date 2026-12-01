use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use tokio::sync::oneshot;

use super::process_table::{self, Identity, Probe, Process, Snapshot};
use crate::result::{Cleanup, CleanupState, LeftoverProcess, RunResult};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
// The wrappers have no exit callback. Inspect only the provider between scans.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const SETTLEMENT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_TRACKED: usize = 4096;
const MAX_LEFTOVERS: usize = 32;

#[derive(Default)]
pub(super) struct Monitor(Mutex<Launch>);

#[derive(Default)]
enum Launch {
    #[default]
    Pending,
    Unavailable,
    Sampling(Sampler),
}

struct Sampler {
    stop: mpsc::SyncSender<()>,
    settled: Arc<AtomicBool>,
    done: oneshot::Receiver<Tracking>,
}

impl Monitor {
    pub(super) fn started(&self, pid: u32, pgid: Option<u32>) {
        let launch = Sampler::start(pid, pgid).map_or(Launch::Unavailable, Launch::Sampling);
        *self.0.lock().unwrap() = launch;
    }

    pub(super) async fn stop(
        &self,
        cancel: impl Future<Output = ()>,
        timeout: Option<Duration>,
        timed_out: &mut Option<u64>,
    ) {
        if let Some(timeout) = timeout {
            tokio::select! {
                () = cancel => {}
                () = tokio::time::sleep(timeout) => *timed_out = Some(timeout.as_secs()),
            }
        } else {
            cancel.await;
        }
        // Request the sample before yielding the stop to the wrapper. A slow
        // or busy process table must never hold up the wrapper's signal.
        if let Launch::Sampling(sampler) = &*self.0.lock().unwrap() {
            let _ = sampler.stop.try_send(());
        }
    }

    pub(super) async fn finish(&self, result: &mut RunResult, observer: &super::Progress) {
        let launch = std::mem::take(&mut *self.0.lock().unwrap());
        let cleanup = match launch {
            Launch::Pending => return,
            Launch::Unavailable => unavailable(0, false),
            Launch::Sampling(sampler) => sampler.finish().await,
        };
        observer.cleanup(&cleanup);
        result.cleanup = Some(cleanup);
    }
}

impl Sampler {
    fn start(pid: u32, pgid: Option<u32>) -> Option<Self> {
        // Capture the identity before the wrapper can reap the child and release its PID.
        let mut tracking = Tracking::new(&process_table::inspect(pid).ok()?, pgid);
        let (stop, requests) = mpsc::sync_channel(1);
        let (complete, done) = oneshot::channel();
        let settled = Arc::new(AtomicBool::new(false));
        let worker_settled = settled.clone();
        thread::Builder::new()
            .name("due-process-sampler".into())
            .spawn(move || {
                tracking.sample_until_settled(requests, &worker_settled);
                let _ = complete.send(tracking);
            })
            .ok()?;
        Some(Self {
            stop,
            settled,
            done,
        })
    }

    async fn finish(self) -> Cleanup {
        self.settled.store(true, Ordering::Relaxed);
        drop(self.stop);
        let (handoff, tracking) = oneshot::channel::<Tracking>();
        let (finish, report) = oneshot::channel();
        // Start alongside any in-flight scan. A plain thread also keeps a stuck
        // inspection from holding the runtime open after the timeout.
        if thread::Builder::new()
            .name("due-process-settlement".into())
            .spawn(move || {
                #[cfg(feature = "cli-test-fixture")]
                if let Some(sync) = TestSync::from_env()
                    && sync.mode == "stall"
                {
                    sync.mark("final-started");
                    sync.wait_for("release-final");
                }
                let snapshot = process_table::list().ok();
                if let Ok(tracking) = tracking.blocking_recv() {
                    let _ = finish.send(tracking.report(snapshot, process_table::probe));
                }
            })
            .is_err()
        {
            return unavailable(1, false);
        }
        let mut known = (1, false);
        tokio::time::timeout(SETTLEMENT_TIMEOUT, async {
            let tracking = self.done.await.ok()?;
            known = (tracking.tracked.len(), tracking.truncated);
            handoff.send(tracking).ok()?;
            report.await.ok()
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| unavailable(known.0, known.1))
    }
}

struct Tracking {
    provider: Identity,
    pgid: Option<u32>,
    owns_session: bool,
    exit_sampled: bool,
    tracked: HashMap<Identity, u32>,
    truncated: bool,
    failed: bool,
}

impl Tracking {
    fn new(provider: &Process, pgid: Option<u32>) -> Self {
        Self {
            provider: provider.identity,
            pgid,
            owns_session: provider.session == Some(provider.identity.pid),
            exit_sampled: false,
            tracked: HashMap::from([(provider.identity, provider.pgid)]),
            truncated: false,
            failed: false,
        }
    }

    fn sample_until_settled(&mut self, requests: mpsc::Receiver<()>, settled: &AtomicBool) {
        #[cfg(feature = "cli-test-fixture")]
        let sync = TestSync::from_env();
        let mut next_sample = Instant::now();
        loop {
            let mut wait = next_sample.saturating_duration_since(Instant::now());
            if !self.exit_sampled {
                wait = wait.min(EXIT_POLL_INTERVAL);
            }
            let requested = match requests.recv_timeout(wait) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if settled.load(Ordering::Relaxed) {
                break;
            }
            let exited = !self.exit_sampled && process_table::exited(self.provider);
            let now = Instant::now();
            let periodic = now >= next_sample;
            if periodic {
                next_sample = now + SAMPLE_INTERVAL;
            }
            if requested || exited || periodic {
                if settled.load(Ordering::Relaxed) {
                    break;
                }
                #[cfg(feature = "cli-test-fixture")]
                if let Some(sync) = &sync {
                    // Isolate the scan being exercised by each handshake.
                    if !requested
                        && !exited
                        && (sync.mode == "stop" || (sync.mode == "late" && self.exit_sampled))
                    {
                        continue;
                    }
                    if requested && sync.mode == "stop" {
                        sync.wait_for("tool.pid");
                    }
                }
                match process_table::list() {
                    Ok(snapshot) => self.observe(&snapshot),
                    Err(_) => self.failed = true,
                }
                self.exit_sampled |= exited;
                #[cfg(feature = "cli-test-fixture")]
                if let Some(sync) = &sync {
                    sync.after_sample(self, requested, exited);
                }
            }
        }
    }

    fn observe(&mut self, snapshot: &Snapshot) {
        self.truncated |= snapshot.truncated;
        let pid = self.provider.pid;
        let root = snapshot
            .processes
            .iter()
            .find(|process| process.identity.pid == pid);
        let group_valid = root.is_none_or(|root| root.identity == self.provider);
        // An inherited session also contains Due and unrelated processes.
        if group_valid && root.is_some_and(|root| root.session == Some(pid)) {
            self.owns_session = true;
        }

        let mut children: HashMap<u32, Vec<&Process>> = HashMap::new();
        let mut parents = Vec::new();
        for process in &snapshot.processes {
            if self.tracked.contains_key(&process.identity)
                || (group_valid
                    && (self.pgid == Some(process.pgid)
                        || (self.owns_session && process.session == Some(pid))))
            {
                self.track(process);
                parents.push(process.identity.pid);
            }
            children.entry(process.ppid).or_default().push(process);
        }
        // Removing each parent key also bounds the walk if processes changed
        // parents while the listing was being read.
        while let Some(pid) = parents.pop() {
            if let Some(processes) = children.remove(&pid) {
                for process in processes {
                    self.track(process);
                    parents.push(process.identity.pid);
                }
            }
        }
    }

    fn track(&mut self, process: &Process) {
        let at_limit = self.tracked.len() == MAX_TRACKED;
        match self.tracked.entry(process.identity) {
            Entry::Occupied(mut entry) => {
                entry.insert(process.pgid);
            }
            Entry::Vacant(entry) if !at_limit => {
                entry.insert(process.pgid);
            }
            Entry::Vacant(_) => {
                self.truncated = true;
            }
        }
    }

    fn report(
        mut self,
        snapshot: Option<Snapshot>,
        mut probe: impl FnMut(u32) -> Probe,
    ) -> Cleanup {
        let Some(snapshot) = snapshot else {
            return unavailable(self.tracked.len(), self.truncated);
        };
        self.truncated |= snapshot.truncated;
        if self.failed {
            return unavailable(self.tracked.len(), self.truncated);
        }
        self.observe(&snapshot);
        let mut listed: HashMap<_, _> = snapshot
            .processes
            .into_iter()
            .map(|process| (process.identity.pid, process))
            .collect();
        let mut candidates = BTreeMap::new();
        for (&identity, &pgid) in &self.tracked {
            if identity.pid != self.provider.pid {
                // For an unreadable PID, use the last group's metadata once.
                let candidate = candidates
                    .entry(identity.pid)
                    .or_insert((identity.start, pgid));
                *candidate = (*candidate).max((identity.start, pgid));
            }
        }
        let mut leftovers = Vec::new();
        let mut leftovers_truncated = false;
        for (pid, (_, last_group)) in candidates {
            let process = listed.remove(&pid).map_or_else(|| probe(pid), Probe::Read);
            let (pgid, name, verified) = match process {
                Probe::Read(process)
                    if process.alive && self.tracked.contains_key(&process.identity) =>
                {
                    (process.pgid, Some(process.name), true)
                }
                Probe::Unreadable => (last_group, None, false),
                _ => continue,
            };
            if leftovers.len() == MAX_LEFTOVERS {
                leftovers_truncated = true;
                break;
            }
            leftovers.push(LeftoverProcess {
                pid,
                pgid,
                name,
                verified,
            });
        }
        Cleanup {
            state: if leftovers.is_empty() {
                CleanupState::Clean
            } else {
                CleanupState::Leftovers
            },
            tracked: self.tracked.len(),
            tracking_truncated: self.truncated,
            leftovers,
            leftovers_truncated,
        }
    }
}

fn unavailable(tracked: usize, tracking_truncated: bool) -> Cleanup {
    Cleanup {
        state: CleanupState::Unavailable,
        tracked,
        tracking_truncated,
        leftovers: Vec::new(),
        leftovers_truncated: false,
    }
}

#[cfg(feature = "cli-test-fixture")]
struct TestSync {
    mode: std::ffi::OsString,
    root: std::path::PathBuf,
}

#[cfg(feature = "cli-test-fixture")]
impl TestSync {
    fn from_env() -> Option<Self> {
        Some(Self {
            mode: std::env::var_os("DUE_TEST_CLEANUP_SYNC")?,
            root: std::env::current_dir().ok()?,
        })
    }

    fn mark(&self, file: &str) {
        let _ = std::fs::write(self.root.join(file), []);
    }

    fn wait_for(&self, file: &str) {
        let path = self.root.join(file);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn after_sample(&self, tracking: &Tracking, requested: bool, exited: bool) {
        if self.mode == "late" && exited {
            self.mark("exit-sampled");
        }
        if (self.mode == "sample" || (self.mode == "stop" && requested))
            && let Ok(entry) = std::fs::read_to_string(self.root.join("tool.pid"))
            && let mut fields = entry.split_ascii_whitespace()
            && let (Some(pid), Some(sec), Some(usec)) =
                (fields.next(), fields.next(), fields.next())
            && let (Ok(pid), Ok(sec), Ok(usec)) = (pid.parse(), sec.parse(), usec.parse())
            && tracking.tracked.contains_key(&Identity {
                pid,
                start: (sec, usec),
            })
        {
            self.mark("tool-sampled");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, ppid: u32, pgid: u32, session: u32) -> Process {
        Process {
            identity: Identity { pid, start: (1, 0) },
            ppid,
            pgid,
            session: Some(session),
            alive: true,
            name: format!("process-{pid}"),
        }
    }

    #[test]
    fn cleanup_checks_exact_identities_and_ignores_the_inherited_session() {
        let mut tracking = Tracking::new(&process(2, 1, 2, 1), Some(2));
        tracking.observe(&Snapshot {
            processes: vec![
                process(2, 1, 2, 1),
                process(3, 2, 3, 3),
                process(4, 3, 4, 4),
                process(5, 1, 2, 1),
                process(6, 1, 1, 1),
            ],
            truncated: false,
        });
        tracking.exit_sampled = true;
        let mut zombie = process(3, 1, 3, 3);
        zombie.alive = false;
        let mut reused = process(5, 1, 1, 1);
        reused.identity.start = (2, 0);
        let cleanup = tracking.report(
            Some(Snapshot {
                processes: vec![zombie, process(4, 1, 4, 4), reused, process(6, 1, 1, 1)],
                truncated: false,
            }),
            |_| Probe::Gone,
        );
        assert_eq!(cleanup.state, CleanupState::Leftovers);
        assert_eq!(cleanup.tracked, 4);
        assert_eq!(cleanup.leftovers.len(), 1);
        assert_eq!(cleanup.leftovers[0].pid, 4);
        assert!(cleanup.leftovers[0].verified);
    }

    #[test]
    fn cleanup_reports_tracking_and_survivor_limits() {
        let tracking = Tracking::new(&process(2, 1, 2, 1), Some(2));
        let cleanup = tracking.report(
            Some(Snapshot {
                processes: (2..2 + MAX_TRACKED as u32 + 1)
                    .map(|pid| process(pid, 1, 2, 1))
                    .collect(),
                truncated: false,
            }),
            |_| Probe::Gone,
        );
        assert_eq!(cleanup.state, CleanupState::Leftovers);
        assert_eq!(cleanup.tracked, MAX_TRACKED);
        assert_eq!(cleanup.leftovers.len(), MAX_LEFTOVERS);
        assert!(cleanup.tracking_truncated);
        assert!(cleanup.leftovers_truncated);
    }

    #[test]
    fn ancestry_reaches_a_reparented_tracked_process_with_the_same_start_time() {
        let mut tracking = Tracking::new(&process(2, 1, 2, 1), Some(2));
        tracking.observe(&Snapshot {
            processes: vec![
                process(2, 1, 2, 1),
                process(3, 2, 3, 3),
                process(4, 2, 4, 4),
            ],
            truncated: false,
        });
        let mut exited = process(3, 1, 3, 3);
        exited.alive = false;
        let mut reused = process(4, 1, 4, 4);
        reused.identity.start = (2, 0);
        let mut reused_provider = process(2, 1, 2, 1);
        reused_provider.identity.start = (2, 0);
        tracking.observe(&Snapshot {
            processes: vec![
                exited,
                reused,
                reused_provider,
                process(5, 3, 5, 5),
                process(6, 4, 6, 6),
                process(7, 2, 2, 1),
            ],
            truncated: false,
        });
        let cleanup = tracking.report(
            Some(Snapshot {
                processes: [5, 6, 7]
                    .into_iter()
                    .map(|pid| process(pid, 1, pid, pid))
                    .collect(),
                truncated: false,
            }),
            |_| Probe::Gone,
        );
        assert_eq!(cleanup.tracked, 4);
        assert_eq!(
            cleanup.leftovers.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [5]
        );
    }

    #[test]
    fn unreadable_survivors_show_last_observed_group_and_an_unverified_identity() {
        let mut tracking = Tracking::new(&process(2, 1, 2, 1), Some(2));
        tracking.observe(&Snapshot {
            processes: vec![
                process(2, 1, 2, 1),
                process(3, 2, 9, 1),
                process(4, 2, 8, 1),
            ],
            truncated: false,
        });
        let cleanup = tracking.report(
            Some(Snapshot {
                processes: vec![process(2, 1, 2, 1)],
                truncated: false,
            }),
            |pid| {
                if pid == 3 {
                    Probe::Unreadable
                } else {
                    Probe::Gone
                }
            },
        );
        assert_eq!(cleanup.state, CleanupState::Leftovers);
        assert_eq!(cleanup.leftovers.len(), 1);
        let leftover = &cleanup.leftovers[0];
        assert_eq!(leftover.pid, 3);
        assert_eq!(leftover.pgid, 9);
        assert!(!leftover.verified);
        assert_eq!(leftover.name, None);
    }
}
