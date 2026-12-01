//! Codex configuration for a one-shot run, from the turn_context record the
//! run wrote to its rollout.

use std::{
    ffi::OsString,
    ops::ControlFlow,
    path::{Path, PathBuf},
    time::Duration,
};

use due_session::{Roots, SessionFile};
use serde_json::Value;

use crate::{provenance, result::ConfiguredSettings};

/// Longest rollout line Due reads, in bytes. Longer lines, usually tool
/// output, are read past without being held.
pub(super) const MAX_LINE: usize = 1024 * 1024;

/// How long a rollout lookup may take before the result goes without it.
pub(super) const DEADLINE: Duration = Duration::from_secs(2);

/// The Codex home the child sees: its `CODEX_HOME`, or `.codex` in its
/// `HOME`. A relative `CODEX_HOME` is taken from the child's working directory.
pub(super) fn codex_home(lookup: impl Fn(&str) -> Option<OsString>, cwd: &Path) -> Option<PathBuf> {
    let set = |name| lookup(name).filter(|value| !value.is_empty());
    set("CODEX_HOME")
        .map(|home| cwd.join(home))
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".codex")))
}

/// The session's rollout under a Codex home: an exact match for the thread
/// ID, ignoring case for UUIDs, in the file Codex writes, as the resume check
/// finds it. This walks the whole Codex history.
fn locate(home: &Path, id: &str) -> Option<SessionFile> {
    // The Claude and pilot roots are never read by due_session::codex.
    let roots = Roots::new(home, home, home);
    super::resume::exact_session(due_session::codex(&roots), id)
}

/// Where a run will look for its turn_context record.
pub(super) struct Mark {
    home: PathBuf,
    /// The rollout of a resumed session, found before launch.
    file: Option<SessionFile>,
    /// Bytes of records already in that rollout before launch.
    start: u64,
}

impl Mark {
    /// A fresh rollout holds only this run.
    pub(super) fn fresh(home: PathBuf) -> Self {
        Self {
            home,
            file: None,
            start: 0,
        }
    }

    /// The rollout of the session a run resumes, and where the run's records
    /// will start in it. None when that rollout cannot be found or read, so
    /// no record can be attributed to the run.
    pub(super) fn resumed(home: PathBuf, id: &str) -> Option<Self> {
        let file = locate(&home, id)?;
        let start = file.content_len().ok()?;
        Some(Self {
            home,
            file: Some(file),
            start,
        })
    }

    /// The file to read after the run. A rollout found before launch is
    /// read again without another walk: its plain copy if Codex wrote one
    /// beside a compressed file, otherwise the same path. Only a rollout that
    /// moved, or a fresh one, is looked up.
    fn rollout(&self, id: &str) -> Option<SessionFile> {
        if let Some(file) = &self.file {
            if file.compressed
                && let Some(plain) = file
                    .path
                    .to_str()
                    .and_then(|path| path.strip_suffix(".zst"))
                    .map(PathBuf::from)
                    .filter(|plain| plain.is_file())
                    .and_then(SessionFile::from_path)
            {
                return Some(plain);
            }
            if file.path.is_file() {
                return Some(file.clone());
            }
        }
        locate(&self.home, id)
    }

    /// The first turn_context record at or after the mark: the one written
    /// for the run's turn. Empty when there is none, when it names neither a
    /// model nor an effort, or when it is longer than [`MAX_LINE`].
    pub(super) fn configured(&self, id: &str) -> ConfiguredSettings {
        let Some(file) = self.rollout(id) else {
            return ConfiguredSettings::default();
        };
        let mut found = ConfiguredSettings::default();
        let read = file.lines_from(self.start, MAX_LINE, |line, complete| {
            if !contains(line, b"turn_context") {
                return ControlFlow::Continue(());
            }
            if !complete {
                // Codex writes the record type near the start of a line.
                return if contains(line, br#""type":"turn_context""#) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                };
            }
            match serde_json::from_slice::<Value>(line) {
                Ok(record) if provenance::is_codex_turn_context(&record) => {
                    found = provenance::codex_turn_context(&record);
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            }
        });
        match read {
            Ok(()) => found,
            Err(_) => ConfiguredSettings::default(),
        }
    }
}

fn contains(line: &[u8], needle: &[u8]) -> bool {
    line.windows(needle.len()).any(|window| window == needle)
}

/// Run blocking file reads off the async executor within `deadline`. None
/// when no runtime can schedule them, the task fails or the deadline passes;
/// a read still running then finishes unobserved.
pub(super) async fn blocking<T: Send + 'static>(
    deadline: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    tokio::time::timeout(deadline, runtime.spawn_blocking(work))
        .await
        .ok()?
        .ok()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::result::ConfiguredSource;

    const ID: &str = "01a22497-bb5c-75e3-848e-ac796bcf919b";

    fn context(model: &str, effort: &str) -> String {
        json!({"timestamp":"2026-12-01T00:00:00Z","type":"turn_context","payload":{
            "turn_id":"t","model":model,"effort":effort,"approval_policy":"never",
            "sandbox_policy":{"type":"read-only"},"cwd":"/work"}})
        .to_string()
    }

    fn lines(lines: &[String]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    fn write(home: &Path, directory: &str, records: &[String]) -> PathBuf {
        let directory = home.join(directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!("rollout-2026-12-01T00-00-00-{ID}.jsonl"));
        fs::write(&path, lines(records)).unwrap();
        path
    }

    fn append(path: &Path, records: &[String]) {
        let mut text = fs::read_to_string(path).unwrap();
        text.push_str(&lines(records));
        fs::write(path, text).unwrap();
    }

    #[test]
    fn the_codex_home_is_the_one_the_child_sees() {
        let cwd = Path::new("/work");
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        assert_eq!(
            codex_home(env(&[("CODEX_HOME", "/codex"), ("HOME", "/home")]), cwd),
            Some(PathBuf::from("/codex"))
        );
        assert_eq!(
            codex_home(env(&[("CODEX_HOME", "relative")]), cwd),
            Some(PathBuf::from("/work/relative"))
        );
        assert_eq!(
            codex_home(env(&[("CODEX_HOME", ""), ("HOME", "/home")]), cwd),
            Some(PathBuf::from("/home/.codex"))
        );
        assert_eq!(codex_home(env(&[]), cwd), None);
    }

    #[test]
    fn a_fresh_rollout_reports_its_first_turn_context() {
        let home = tempfile::tempdir().unwrap();
        write(
            home.path(),
            "sessions/2026/12/01",
            &[
                json!({"type":"session_meta","payload":{"id":ID,"model":"meta"}}).to_string(),
                json!({"type":"response_item","payload":{"type":"message","content":"turn_context"}})
                    .to_string(),
                context("gpt-6.2-astra", "high"),
                json!({"type":"event_msg","payload":{"type":"task_complete"}}).to_string(),
                context("later-client", "low"),
            ],
        );
        let mark = Mark::fresh(home.path().to_owned());
        let configured = mark.configured(ID);
        assert_eq!(configured.model.as_deref(), Some("gpt-6.2-astra"));
        assert_eq!(configured.effort.as_deref(), Some("high"));
        assert_eq!(configured.source, Some(ConfiguredSource::CodexTurnContext));
        // UUIDs match without regard to case, as the resume check does.
        assert!(!mark.configured(&ID.to_uppercase()).is_empty());
    }

    #[test]
    fn a_resumed_rollout_reports_the_first_record_after_the_mark_without_a_second_walk() {
        let home = tempfile::tempdir().unwrap();
        let earlier = [
            context("old-model", "low"),
            json!({"type":"event_msg","payload":{"type":"task_complete"}}).to_string(),
        ];
        let path = write(home.path(), "archived_sessions", &earlier);
        let mark = Mark::resumed(home.path().to_owned(), ID).unwrap();
        assert_eq!(mark.start, fs::metadata(&path).unwrap().len());
        // Without a new record, nothing is attributed to the run.
        assert!(mark.configured(ID).is_empty());
        append(
            &path,
            &[
                context("new-model", "medium"),
                context("other-client", "xhigh"),
            ],
        );
        // The file found before launch is read again, even under another ID.
        let configured = mark.configured("not-looked-up");
        assert_eq!(configured.model.as_deref(), Some("new-model"));
        assert_eq!(configured.effort.as_deref(), Some("medium"));
    }

    #[test]
    fn a_compressed_rollout_rewritten_plain_is_read_at_the_same_offset() {
        let home = tempfile::tempdir().unwrap();
        let earlier = lines(&[context("old-model", "low"), context("older-model", "low")]);
        let directory = home.path().join("sessions/2026/12/01");
        fs::create_dir_all(&directory).unwrap();
        let plain = directory.join(format!("rollout-2026-12-01T00-00-00-{ID}.jsonl"));
        let mut compressed = plain.clone().into_os_string();
        compressed.push(".zst");
        // A zstd frame of the earlier records, written without the zstd crate:
        // a raw block holds them uncompressed.
        fs::write(&compressed, zstd_raw_frame(earlier.as_bytes())).unwrap();
        let mark = Mark::resumed(home.path().to_owned(), ID).unwrap();
        assert!(mark.file.as_ref().unwrap().compressed);
        assert_eq!(mark.start, earlier.len() as u64);
        fs::write(
            &plain,
            earlier.clone() + &lines(&[context("new-model", "high")]),
        )
        .unwrap();
        assert_eq!(mark.configured(ID).model.as_deref(), Some("new-model"));
    }

    /// A single-segment zstd frame with one raw block and no checksum.
    fn zstd_raw_frame(content: &[u8]) -> Vec<u8> {
        // Two content-size bytes hold sizes from 256 to 65791.
        assert!((256..65_792).contains(&content.len()));
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
        // Frame header: single segment, two-byte content size.
        frame.push(0b0110_0000);
        let size = (content.len() - 256) as u16;
        frame.extend_from_slice(&size.to_le_bytes());
        // Last block, raw, of the content's size.
        let header = ((content.len() as u32) << 3) | 1;
        frame.extend_from_slice(&header.to_le_bytes()[..3]);
        frame.extend_from_slice(content);
        frame
    }

    #[test]
    fn lines_over_the_cap_are_skipped_but_never_misattributed() {
        let home = tempfile::tempdir().unwrap();
        let output = "x".repeat(MAX_LINE + 10);
        let tool = json!({"type":"response_item","payload":{"output":output}}).to_string();
        write(
            home.path(),
            "sessions/2026/12/01",
            &[tool.clone(), context("after-output", "high")],
        );
        let mark = Mark::fresh(home.path().to_owned());
        assert_eq!(mark.configured(ID).model.as_deref(), Some("after-output"));
        // An oversized turn_context cannot be read; a later one is not used.
        let big = json!({"type":"turn_context","payload":{"model":"big","effort":"high",
            "instructions":output}})
        .to_string();
        assert!(big.starts_with(r#"{"type":"turn_context""#));
        write(
            home.path(),
            "sessions/2026/12/01",
            &[tool, big, context("other-client", "low")],
        );
        assert!(mark.configured(ID).is_empty());
    }

    #[test]
    fn missing_and_malformed_rollouts_report_nothing() {
        let home = tempfile::tempdir().unwrap();
        assert!(Mark::resumed(home.path().to_owned(), ID).is_none());
        let mark = Mark::fresh(home.path().to_owned());
        assert!(mark.configured(ID).is_empty());
        write(
            home.path(),
            "sessions/2026/12/01",
            &[
                "{\"type\":\"turn_context\",\"payload\":".into(),
                context("good-model", "high"),
            ],
        );
        // A truncated line is not a record; the next record is the first.
        assert_eq!(mark.configured(ID).model.as_deref(), Some("good-model"));
        write(
            home.path(),
            "sessions/2026/12/01",
            &[
                json!({"type":"turn_context","payload":{"model":"bad\u{0}model","effort":7}})
                    .to_string(),
                context("other-client", "high"),
            ],
        );
        // The first record decides, even when it names nothing usable.
        assert!(mark.configured(ID).is_empty());
        assert!(mark.configured("01a22497").is_empty());
    }

    #[tokio::test]
    async fn a_lookup_past_its_deadline_is_abandoned() {
        let slow = blocking(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_millis(500));
            ConfiguredSettings::new(ConfiguredSource::CodexTurnContext, Some("late"), None)
        })
        .await;
        assert!(slow.is_none());
        let quick = blocking(Duration::from_secs(5), || 7).await;
        assert_eq!(quick, Some(7));
    }
}
