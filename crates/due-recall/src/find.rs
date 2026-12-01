//! Place indexed matches on the turn timeline used by session history.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::time::{Duration, Instant};

use due_session::TurnStart;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Limits;
use crate::archive::{self, ArchiveEntry};
use crate::index::{self, IndexError, IndexedFile, Match, SearchOpts};
use crate::sessions::{self, Ctx, Error, SearchHit, SearchResult, SessionRow};
use crate::transcript::Projection;

pub type FindResult = SearchResult<FindHit>;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FindHit {
    #[serde(flatten)]
    pub row: SessionRow,
    pub match_count: usize,
    /// Null when the file could not be used to count turns.
    pub turns_total: Option<usize>,
    pub matches: Vec<FindMatch>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FindMatch {
    #[serde(flatten)]
    pub record: Match,
    /// One-based turn number, as accepted by session last --turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnplacedReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnplacedReason {
    MissingFile,
    CompressedFile,
    ChangedFile,
    UnreadableFile,
    MissingTimestamp,
    NoTurns,
    BeforeFirstTurn,
    AmbiguousTurn,
    Budget,
}

pub(crate) struct FindSource {
    pub entry: ArchiveEntry,
    pub file: IndexedFile,
    pub text: Vec<String>,
}

/// Reserve space before opening a file, using the widest values we can return.
pub(crate) fn placement_budget(matches: usize) -> usize {
    const TOTAL: usize = r#","turns_total":"#.len() + usize::MAX.ilog10() as usize + 1;
    const MATCH: usize = r#","reason":"before_first_turn""#.len();
    TOTAL + matches * MATCH
}

#[derive(Clone, Copy)]
pub(crate) struct PlacementClock {
    started: Instant,
    budget: Duration,
}

impl PlacementClock {
    fn new(ms: usize) -> Self {
        Self {
            started: Instant::now(),
            budget: Duration::from_millis(ms as u64),
        }
    }

    fn check(self) -> Result<(), PlaceError> {
        crate::cancel::check()?;
        if self.started.elapsed() >= self.budget {
            return Err(UnplacedReason::Budget.into());
        }
        Ok(())
    }

    pub(crate) fn check_read(self) -> io::Result<()> {
        self.check().map_err(io::Error::other)
    }

    fn read<T>(self, result: io::Result<T>) -> Result<T, PlaceError> {
        // ArchiveReader also polls cancellation. Check before classifying its I/O errors.
        crate::cancel::check()?;
        match result {
            Ok(value) => {
                self.check()?;
                Ok(value)
            }
            Err(error) => match error
                .get_ref()
                .and_then(|error| error.downcast_ref::<PlaceError>())
            {
                Some(PlaceError::Unplaced(UnplacedReason::Budget)) => {
                    Err(UnplacedReason::Budget.into())
                }
                _ if error.kind() == io::ErrorKind::NotFound => {
                    Err(UnplacedReason::MissingFile.into())
                }
                _ => Err(UnplacedReason::UnreadableFile.into()),
            },
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum PlaceError {
    #[error(transparent)]
    Stopped(#[from] IndexError),
    #[error("unplaced match: {0:?}")]
    Unplaced(UnplacedReason),
}

impl From<UnplacedReason> for PlaceError {
    fn from(reason: UnplacedReason) -> Self {
        Self::Unplaced(reason)
    }
}

/// Search, then place matches in the turns of the sessions on the returned page.
/// The omitted counts default to five sessions and three matches per session.
pub fn find(ctx: &Ctx, opts: &SearchOpts) -> Result<FindResult, Error> {
    let mut opts = opts.clone();
    opts.limit.get_or_insert(5);
    opts.per_session.get_or_insert(3);
    let mut sources = Vec::new();
    let SearchResult {
        query,
        mode,
        expression,
        sessions_matched,
        returned,
        offset,
        next_offset,
        hits,
        truncated_by,
        hidden,
        exhaustive,
        absence_is_proof,
        mut note,
        coverage,
    } = sessions::search_inner(ctx, &opts, Some(&mut sources))?;
    let clock = PlacementClock::new(ctx.limits.find_budget_ms);
    let mut budget_exhausted = false;
    let hits = hits
        .into_iter()
        .zip(sources)
        .map(|(hit, source)| {
            let placed = match place(&source, &hit.matches, &ctx.limits, clock) {
                Ok(placement) => Ok(placement),
                Err(PlaceError::Unplaced(reason)) => {
                    budget_exhausted |= reason == UnplacedReason::Budget;
                    Err(reason)
                }
                Err(PlaceError::Stopped(error)) => return Err(Error::from(error)),
            };
            Ok(located(hit, placed))
        })
        .collect::<Result<_, Error>>()?;
    if budget_exhausted {
        let message = format!(
            "turn placement exhausted DUE_RECALL_FIND_BUDGET_MS ({} ms)",
            ctx.limits.find_budget_ms
        );
        note = Some(match note {
            Some(note) => format!("{note}; {message}"),
            None => message,
        });
    }
    crate::cancel::check()?;
    Ok(FindResult {
        query,
        mode,
        expression,
        sessions_matched,
        returned,
        offset,
        next_offset,
        hits,
        truncated_by,
        hidden,
        exhaustive,
        absence_is_proof,
        note,
        coverage,
    })
}

#[derive(Clone, Copy, Default)]
struct Anchor {
    offset: Option<u64>,
    timestamp: Option<i64>,
}

struct Placement {
    starts: Vec<TurnStart>,
    anchors: Vec<Anchor>,
}

// An ongoing append may update size, mtime and ctime during the read. Check
// identity separately before trusting another sample of the indexed prefix.
fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (before.dev(), before.ino()) == (after.dev(), after.ino())
    }
    #[cfg(not(unix))]
    {
        matches!((before.created(), after.created()), (Ok(a), Ok(b)) if a == b)
    }
}

fn verify_prefix(source: &FindSource, clock: PlacementClock) -> Result<(), PlaceError> {
    let file = &source.file;
    let hashes = clock.read(index::read_region_hashes(&source.entry.file, file.offset))?;
    if hashes != file.hashes {
        return Err(UnplacedReason::ChangedFile.into());
    }
    Ok(())
}

fn place(
    source: &FindSource,
    matches: &[Match],
    limits: &Limits,
    clock: PlacementClock,
) -> Result<Placement, PlaceError> {
    use UnplacedReason::{ChangedFile, CompressedFile};

    clock.check()?;
    let entry = &source.entry;
    let file = &source.file;
    let before = clock.read(fs::metadata(&entry.file))?;
    if archive::is_compressed(&entry.file) {
        return Err(CompressedFile.into());
    }
    if entry.file != file.path
        || before.len() < file.size
        || (before.len() == file.size
            && index::mtime_ns(clock.read(before.modified())?) != file.mtime_ns)
    {
        return Err(ChangedFile.into());
    }
    verify_prefix(source, clock)?;

    let mut source_entry = entry.clone();
    // Fold the indexed prefix of a growing file. In particular, a suffix
    // can resolve a pending prompt and retroactively move a turn boundary.
    source_entry.size_bytes = if before.len() > file.size {
        file.offset
    } else {
        file.size
    };
    let mut projection = clock.read(Projection::for_find(
        &source_entry,
        limits,
        file.inherited_end,
        clock,
    ))?;
    let wanted: HashMap<_, _> = matches
        .iter()
        .enumerate()
        .map(|(i, m)| (m.index, i))
        .collect();
    let mut anchors = vec![Anchor::default(); matches.len()];
    let mut verified = 0;
    while let Some(record) = projection.next() {
        if record.index.is_multiple_of(32) {
            clock.check()?;
        }
        let Some(&i) = wanted.get(&record.index) else {
            continue;
        };
        let Some(text) = &record.text else {
            return Err(ChangedFile.into());
        };
        let projected_text = if limits.index_redact {
            crate::redact::redact_str(text)
        } else {
            text.into()
        };
        if projection.state().offset > file.offset
            || projected_text != source.text[i]
            || index::kind_str(record.kind) != matches[i].kind
            || record.name != matches[i].name
        {
            return Err(ChangedFile.into());
        }
        verified += 1;
        let line = projection.source_line();
        let timestamp = serde_json::from_slice::<Value>(line)
            .or_else(|_| serde_json::from_str(&String::from_utf8_lossy(line)))
            .ok()
            .and_then(|line| due_session::record_timestamp_ns(line.get("timestamp")?.as_str()?));
        anchors[i] = Anchor {
            offset: Some(projection.state().offset - line.len() as u64),
            timestamp,
        };
    }
    if let Some(error) = projection.take_read_error() {
        clock.read::<()>(Err(error))?;
    }
    let after = clock.read(fs::metadata(&entry.file))?;
    if verified != matches.len() || projection.state().offset != source_entry.size_bytes {
        return Err(ChangedFile.into());
    }
    if !index::same_snapshot(&before, &after) {
        if after.len() <= before.len() || !same_file(&before, &after) {
            return Err(ChangedFile.into());
        }
        verify_prefix(source, clock)?;
    }
    let starts = projection
        .take_turn_starts()
        .expect("find folds every line");
    clock.check()?;
    Ok(Placement { starts, anchors })
}

fn turn_at(starts: &[TurnStart], anchor: Anchor) -> Result<usize, UnplacedReason> {
    use UnplacedReason::{BeforeFirstTurn, NoTurns};

    if starts.is_empty() {
        return Err(NoTurns);
    }
    let (lower, upper) = match anchor.offset {
        Some(offset) => {
            let mut known = None;
            for (i, start) in starts.iter().enumerate() {
                match start.offset {
                    Some(at) if at <= offset => known = Some(i),
                    Some(_) => {
                        if known.map_or(0, |n| n + 1) == i {
                            return known.map(|n| n + 1).ok_or(BeforeFirstTurn);
                        }
                        return by_timestamp(starts, anchor, known, i);
                    }
                    None => {}
                }
            }
            if known == Some(starts.len() - 1) {
                return Ok(starts.len());
            }
            (known, starts.len())
        }
        None => (None, starts.len()),
    };
    by_timestamp(starts, anchor, lower, upper)
}

fn by_timestamp(
    starts: &[TurnStart],
    anchor: Anchor,
    lower: Option<usize>,
    upper: usize,
) -> Result<usize, UnplacedReason> {
    use UnplacedReason::{AmbiguousTurn, BeforeFirstTurn, MissingTimestamp};

    let stamp = anchor.timestamp.ok_or(MissingTimestamp)?;
    let mut candidate = lower;
    let mut previous = lower.and_then(|i| starts[i].timestamp);
    // Known offsets bound the uncertain range. Decline timing-only placement
    // if a boundary in that range lacks a time or the start clock moves back.
    if lower.is_some() && previous.is_none() {
        return Err(AmbiguousTurn);
    }
    for (i, start) in starts
        .iter()
        .enumerate()
        .take(upper)
        .skip(lower.map_or(0, |i| i + 1))
    {
        let at = start.timestamp.ok_or(AmbiguousTurn)?;
        if previous.is_some_and(|before| at < before) {
            return Err(AmbiguousTurn);
        }
        if at == stamp {
            return Err(AmbiguousTurn);
        }
        if at < stamp {
            candidate = Some(i);
        }
        previous = Some(at);
    }
    candidate.map(|n| n + 1).ok_or(BeforeFirstTurn)
}

fn located(mut hit: SearchHit, placed: Result<Placement, UnplacedReason>) -> FindHit {
    if matches!(placed, Err(UnplacedReason::MissingFile)) {
        hit.row.open_with.clear();
        hit.row.resumable = false;
    }
    let turns_total = placed.as_ref().ok().map(|p| p.starts.len());
    let matches = hit
        .matches
        .into_iter()
        .enumerate()
        .map(|(i, record)| {
            let turn = match &placed {
                Ok(p) => turn_at(&p.starts, p.anchors[i]),
                Err(reason) => Err(*reason),
            };
            FindMatch {
                record,
                turn: turn.ok(),
                reason: turn.err(),
            }
        })
        .collect();
    FindHit {
        row: hit.row,
        match_count: hit.match_count,
        turns_total,
        matches,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn source() -> (tempfile::TempDir, FindSource, Vec<Match>) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("session.jsonl");
        fs::write(
            &path,
            format!(
                "{}\n{}",
                r#"{"type":"user","message":{"role":"user","content":"needle"}}"#,
                "{\"type\":\"progress\"}\n".repeat(4000)
            ),
        )
        .unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let (mtime, size) = (metadata.modified().unwrap(), metadata.len());
        let source = FindSource {
            entry: ArchiveEntry {
                provider: crate::Provider::Claude,
                session_id: "session".into(),
                file: path.clone(),
                size_bytes: size,
                mtime,
                archived: false,
            },
            file: IndexedFile {
                row_id: 1,
                hashes: index::region_hashes(&path, size).unwrap(),
                path,
                size,
                mtime_ns: index::mtime_ns(mtime),
                offset: size,
                inherited_end: None,
            },
            text: vec!["needle".into()],
        };
        let matches = vec![Match {
            index: 0,
            kind: "user".into(),
            name: None,
            excerpt: "needle".into(),
            match_offsets: std::iter::once(0..6).collect(),
        }];
        (temp, source, matches)
    }

    #[test]
    fn stops_inside_an_omitted_run_and_propagates_cancellation() {
        let (_temp, source, matches) = source();
        let polls = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 128);
        let result = crate::cancel::with_stop(Some(stop), || {
            place(
                &source,
                &matches,
                &Limits::default(),
                PlacementClock::new(3000),
            )
        });
        assert!(matches!(
            result,
            Err(PlaceError::Stopped(IndexError::Cancelled))
        ));
    }

    #[test]
    fn a_file_removed_after_the_archive_scan_has_no_resume_command() {
        let (_temp, source, matches) = source();
        let limits = Limits::default();
        let hit = SearchHit {
            row: sessions::row(&source.entry, Default::default(), &limits),
            match_count: 1,
            matches,
        };
        assert!(!hit.row.open_with.is_empty());
        fs::remove_file(&source.entry.file).unwrap();
        let Err(PlaceError::Unplaced(UnplacedReason::MissingFile)) =
            place(&source, &hit.matches, &limits, PlacementClock::new(3000))
        else {
            panic!("the file was deleted");
        };
        let hit = located(hit, Err(UnplacedReason::MissingFile));
        assert!(hit.row.open_with.is_empty());
        assert!(!hit.row.resumable);
        assert_eq!(hit.matches[0].reason, Some(UnplacedReason::MissingFile));
    }

    #[test]
    fn timestamp_fallback_refuses_missing_backwards_or_tied_starts() {
        let anchor = Anchor {
            offset: Some(7),
            timestamp: Some(3),
        };
        let start = |offset, timestamp| TurnStart { offset, timestamp };
        let initial = start(Some(1), Some(1));
        let later = start(Some(9), Some(4));
        assert_eq!(
            turn_at(&[initial, start(None, Some(2)), later], anchor),
            Ok(2)
        );
        for uncertain in [None, Some(0), Some(3)] {
            assert_eq!(
                turn_at(&[initial, start(None, uncertain), later], anchor),
                Err(UnplacedReason::AmbiguousTurn)
            );
        }
        assert_eq!(
            turn_at(
                &[initial, start(None, Some(2)), later],
                Anchor {
                    timestamp: None,
                    ..anchor
                }
            ),
            Err(UnplacedReason::MissingTimestamp)
        );
        assert_eq!(
            turn_at(
                &[initial, start(Some(4), None), later],
                Anchor {
                    timestamp: None,
                    ..anchor
                }
            ),
            Ok(2)
        );
    }
}
