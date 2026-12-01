use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use tokio::sync::oneshot;

use super::process_table::{self, Identity, Process, Snapshot};
use crate::result::{Cleanup, CleanupState, LeftoverProcess, RunResult};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
// The wrappers have no exit callback. Inspect only the provider between scans.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(25);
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
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return None;
        }
        let (stop, requests) = mpsc::sync_channel(1);
        let (complete, done) = oneshot::channel();
        let settled = Arc::new(AtomicBool::new(false));
        let worker_settled = settled.clone();
        thread::Builder::new()
            .name("due-process-sampler".into())
            .spawn(move || {
                let mut tracking = Tracking::new(pid, pgid);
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
        // The final scan runs alongside any scan already in flight. Settlement
        // never waits for two scans in series.
        let (tracking, snapshot) =
            tokio::join!(self.done, tokio::task::spawn_blocking(process_table::list));
        match tracking {
            Ok(tracking) => tracking.report(snapshot.ok().and_then(Result::ok)),
            Err(_) => unavailable(0, false),
        }
    }
}

struct Tracking {
    pid: u32,
    pgid: Option<u32>,
    provider: Option<Identity>,
    owns_session: bool,
    exit_sampled: bool,
    tracked: HashSet<Identity>,
    truncated: bool,
    failed: bool,
}

impl Tracking {
    fn new(pid: u32, pgid: Option<u32>) -> Self {
        Self {
            pid,
            pgid,
            provider: None,
            owns_session: false,
            exit_sampled: false,
            tracked: HashSet::new(),
            truncated: false,
            failed: false,
        }
    }

    fn sample_until_settled(&mut self, requests: mpsc::Receiver<()>, settled: &AtomicBool) {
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
            let exited = !self.exit_sampled && self.provider_exited();
            let now = Instant::now();
            let periodic = now >= next_sample;
            if periodic {
                next_sample = now + SAMPLE_INTERVAL;
            }
            if requested || exited || periodic {
                if settled.load(Ordering::Relaxed) {
                    break;
                }
                match process_table::list() {
                    Ok(snapshot) => self.observe(&snapshot),
                    Err(_) => self.failed = true,
                }
                self.exit_sampled |= exited;
            }
        }
    }

    fn provider_exited(&mut self) -> bool {
        match process_table::inspect(self.pid) {
            Ok(process) => !self.observe_provider(&process) || !process.alive,
            Err(error) if process_gone(&error) => true,
            Err(_) => {
                self.failed = true;
                false
            }
        }
    }

    fn observe_provider(&mut self, process: &Process) -> bool {
        if *self.provider.get_or_insert(process.identity) != process.identity {
            return false;
        }
        // An inherited session also contains Due and unrelated processes.
        // Session membership is evidence only for a provider-owned session.
        self.owns_session |= process.session == Some(self.pid);
        true
    }

    fn observe(&mut self, snapshot: &Snapshot) {
        self.truncated |= snapshot.truncated;
        let root = snapshot
            .processes
            .iter()
            .find(|p| p.identity.pid == self.pid);
        if let Some(root) = root {
            if !self.observe_provider(root) {
                return;
            }
            self.track(root.identity);
        }

        let mut children: HashMap<u32, Vec<&Process>> = HashMap::new();
        for process in &snapshot.processes {
            if self.pgid == Some(process.pgid)
                || (self.owns_session && process.session == Some(self.pid))
            {
                self.track(process.identity);
            }
            children.entry(process.ppid).or_default().push(process);
        }
        // Removing each parent key also bounds the walk if processes changed
        // parents while the listing was being read.
        let mut parents = vec![self.pid];
        while let Some(pid) = parents.pop() {
            if let Some(processes) = children.remove(&pid) {
                for process in processes {
                    self.track(process.identity);
                    parents.push(process.identity.pid);
                }
            }
        }
    }

    fn track(&mut self, identity: Identity) {
        if self.tracked.len() < MAX_TRACKED {
            self.tracked.insert(identity);
        } else if !self.tracked.contains(&identity) {
            self.truncated = true;
        }
    }

    fn report(mut self, snapshot: Option<Snapshot>) -> Cleanup {
        let Some(snapshot) = snapshot else {
            return unavailable(self.tracked.len(), self.truncated);
        };
        self.truncated |= snapshot.truncated;
        if self.failed {
            return unavailable(self.tracked.len(), self.truncated);
        }
        // A quick exit can reach settlement before the polling thread sees it.
        // In that case this single listing also serves as the exit sample.
        if !self.exit_sampled {
            self.observe(&snapshot);
        }
        let mut survivors = snapshot
            .processes
            .into_iter()
            .filter(|process| process.alive && self.tracked.contains(&process.identity));
        let leftovers: Vec<_> = survivors
            .by_ref()
            .take(MAX_LEFTOVERS)
            .map(|process| LeftoverProcess {
                pid: process.identity.pid,
                pgid: process.pgid,
                name: process.name,
            })
            .collect();
        Cleanup {
            state: if leftovers.is_empty() {
                CleanupState::Clean
            } else {
                CleanupState::Leftovers
            },
            tracked: self.tracked.len(),
            tracking_truncated: self.truncated,
            leftovers,
            leftovers_truncated: survivors.next().is_some(),
        }
    }
}

fn process_gone(error: &io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ESRCH) {
        return true;
    }
    error.kind() == io::ErrorKind::NotFound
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
        let mut tracking = Tracking::new(2, Some(2));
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
        let cleanup = tracking.report(Some(Snapshot {
            processes: vec![zombie, process(4, 1, 4, 4), reused, process(6, 1, 1, 1)],
            truncated: false,
        }));
        assert_eq!(cleanup.state, CleanupState::Leftovers);
        assert_eq!(cleanup.tracked, 4);
        assert_eq!(cleanup.leftovers.len(), 1);
        assert_eq!(cleanup.leftovers[0].pid, 4);
    }

    #[test]
    fn cleanup_reports_tracking_and_survivor_limits() {
        let tracking = Tracking::new(2, Some(2));
        let cleanup = tracking.report(Some(Snapshot {
            processes: (2..2 + MAX_TRACKED as u32 + 1)
                .map(|pid| process(pid, 1, 2, 1))
                .collect(),
            truncated: false,
        }));
        assert_eq!(cleanup.state, CleanupState::Leftovers);
        assert_eq!(cleanup.tracked, MAX_TRACKED);
        assert_eq!(cleanup.leftovers.len(), MAX_LEFTOVERS);
        assert!(cleanup.tracking_truncated);
        assert!(cleanup.leftovers_truncated);
    }
}
