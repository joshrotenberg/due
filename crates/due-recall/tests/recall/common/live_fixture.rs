use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use due_recall::archive::{self, ArchiveEntry, Provider, SessionMeta};
use due_recall::index::RefreshReport;
use due_recall::sessions::{self, Ctx, ListOpts};
use due_recall::transcript::{Projection, Record};
use due_recall::{Limits, Paths};

// --- shared setup ------------------------------------------------------------

pub struct Live {
    pub ctx: Ctx,
    pub seed: u64,
    pub started: SystemTime,
    /// Archive files with their size and mtime, taken before anything else ran.
    pub before: HashMap<PathBuf, (u64, SystemTime)>,
    /// A hash of the first 4 KB of every file idle for 10 minutes before the run.
    pub prefixes: HashMap<PathBuf, u64>,
    pub build: RefreshReport,
    /// Every session with its metadata, from the list with subagents.
    pub all: Vec<(ArchiveEntry, SessionMeta)>,
    pub sample: Vec<ArchiveEntry>,
}

pub fn live() -> &'static Live {
    static LIVE: OnceLock<Live> = OnceLock::new();
    LIVE.get_or_init(|| {
        let started = SystemTime::now();
        let paths = Paths {
            home: PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("live-home"),
            ..Paths::from_env()
        };
        let before = snapshot_archives(&paths);
        let idle_before = started - Duration::from_secs(600);
        let prefixes = before
            .iter()
            .filter(|(_, (_, m))| *m <= idle_before)
            .filter_map(|(p, _)| prefix_hash(p).map(|h| (p.clone(), h)))
            .collect();
        let _ = std::fs::remove_dir_all(&paths.home);
        let ctx = Ctx {
            paths,
            limits: Limits::from_env(),
        };
        let build = sessions::reindex(&ctx, false).expect("build the index");
        let entries: HashMap<(Provider, String), ArchiveEntry> = archive::scan_all(&ctx.paths)
            .into_iter()
            .map(|e| ((e.provider, e.session_id.clone()), e))
            .collect();
        let listed = sessions::list(
            &ctx,
            &ListOpts {
                include_subagents: Some(true),
                include_automated: Some(true),
                limit: Some(usize::MAX),
                ..Default::default()
            },
        ).unwrap();
        let all: Vec<(ArchiveEntry, SessionMeta)> = listed
            .sessions
            .into_iter()
            .filter_map(|r| {
                let e = entries.get(&(r.provider, r.session_id.clone()))?.clone();
                Some((e, r.meta))
            })
            .collect();
        let seed = due_recall::env_var("LIVE_SEED")
            .and_then(|value| value.to_str()?.parse().ok())
            .unwrap_or_else(|| {
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            });
        let n = due_recall::env_var("LIVE_SAMPLE")
            .and_then(|value| value.to_str()?.parse().ok())
            .unwrap_or(30);
        let sample = choose_sample(&all, seed, n);
        eprintln!(
            "live: seed {seed} (DUE_RECALL_LIVE_SEED={seed} to repeat); {} sessions, {} sampled; index built in {} ms at {}",
            all.len(),
            sample.len(),
            build.ms,
            ctx.paths.home.display()
        );
        Live {
            ctx,
            seed,
            started,
            before,
            prefixes,
            build,
            all,
            sample,
        }
    })
}

/// xorshift64: deterministic for a seed, and no dependency for one test file.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0.max(1);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Format variety lives at the edges, so for every provider and origin the largest,
/// smallest, newest, and oldest session are always included, plus `n` at random.
fn choose_sample(all: &[(ArchiveEntry, SessionMeta)], seed: u64, n: usize) -> Vec<ArchiveEntry> {
    let mut groups: BTreeMap<(String, String), Vec<&ArchiveEntry>> = BTreeMap::new();
    for (e, m) in all {
        let origin = m.origin.clone().unwrap_or_else(|| "none".into());
        groups
            .entry((e.provider.to_string(), origin))
            .or_default()
            .push(e);
    }
    let mut picked: Vec<ArchiveEntry> = Vec::new();
    let mut seen = HashSet::new();
    let mut take = |e: &ArchiveEntry, picked: &mut Vec<ArchiveEntry>| {
        if seen.insert((e.provider, e.session_id.clone())) {
            picked.push(e.clone());
        }
    };
    for g in groups.values() {
        for e in [
            g.iter().max_by_key(|e| e.size_bytes),
            g.iter().min_by_key(|e| e.size_bytes),
            g.iter().max_by_key(|e| e.mtime),
            g.iter().min_by_key(|e| e.mtime),
        ]
        .into_iter()
        .flatten()
        {
            take(e, &mut picked);
        }
    }
    let mut rng = Rng(seed);
    for _ in 0..n.min(all.len()) {
        let (e, _) = &all[rng.below(all.len())];
        take(e, &mut picked);
    }
    picked
}

pub fn who(e: &ArchiveEntry) -> String {
    format!(
        "{}/{} ({} KB)",
        e.provider,
        e.session_id,
        e.size_bytes / 1024
    )
}

/// Whether a session's file changed after the test started, which a running client does
/// to the sessions it is in. Comparisons involving such a session are skipped, not failed.
pub fn written_during_run(e: &ArchiveEntry, since: SystemTime) -> bool {
    match std::fs::metadata(&e.file) {
        Ok(m) => m.len() != e.size_bytes || m.modified().is_ok_and(|t| t >= since),
        Err(_) => true,
    }
}

pub fn projection(e: &ArchiveEntry, limits: &Limits) -> Vec<Record> {
    Projection::open(e, limits)
        .unwrap_or_else(|err| panic!("open {}: {err}", who(e)))
        .collect()
}

pub fn snapshot_archives(paths: &Paths) -> HashMap<PathBuf, (u64, SystemTime)> {
    let mut out = HashMap::new();
    let mut stack = vec![
        paths.claude_archive.clone(),
        paths.codex_archive.clone(),
        paths.codex_archived.clone(),
    ];
    while let Some(dir) = stack.pop() {
        let Ok(items) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in items.flatten() {
            let p = item.path();
            match item.metadata() {
                Ok(m) if m.is_dir() => stack.push(p),
                Ok(m) => {
                    out.insert(p, (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
                }
                Err(_) => {}
            }
        }
    }
    out
}

/// Identifies a file's existing content, so an append by a running client can be told
/// apart from any other change.
pub fn prefix_hash(p: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::io::Read;
    let mut buf = Vec::with_capacity(4096);
    std::fs::File::open(p)
        .ok()?
        .take(4096)
        .read_to_end(&mut buf)
        .ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    buf.hash(&mut h);
    Some(h.finish())
}

// --- inventory and lookup ----------------------------------------------------
