// `cargo test --offline -p due-core` skips this target because it needs `oneshot`.
// Run it with `cargo test --offline --locked -p due-core --features oneshot --test oneshot`.
#![cfg(unix)]

use std::{
    fs,
    future::pending,
    io,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use due_core::{
    Provider,
    oneshot::{RunOptions, execute_with_parent_env},
    result::{ErrorKind, Status},
};
use tempfile::TempDir;

const PROMPT: &str = "Read this from stdin.\nThis is the second line.\n";
const PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];
const FAKE_PROVIDER: &str = r#"
block_group() {
    /bin/sleep 30 &
    printf '%s\n%s\n' "$$" "$!" > pids.tmp
    /bin/mv pids.tmp pids
    exec /bin/sleep 30
}
if [ "${1:-}" = --version ]; then
    printf 'probe\n' >> version-invocations
    if [ "$mode" = version-block ]; then
        trap '' INT TERM
        block_group
    fi
    printf 'codex-cli %s\n' "$version"
    exit 0
fi
/bin/cat > stdin
case "$mode" in
    fail) printf 'fixture provider failure\n' >&2; exit 7 ;;
    block) block_group ;;
esac

if [ "${0##*/}" = claude ]; then
    printf '%s\n' '{"type":"result","subtype":"success","result":"fixture answer","session_id":"fixture-session","is_error":false}'
else
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --output-last-message|-o) shift; printf 'fixture answer\n' > "$1" ;;
        esac
        shift
    done
    printf '%s\n' '{"type":"thread.started","thread_id":"fixture-session"}'
    printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":2,"output_tokens":1}}'
fi
"#;

struct Fixture {
    directory: TempDir,
    options: RunOptions,
}

impl Fixture {
    fn new(provider: Provider, mode: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join(provider.as_str());
        write_provider(&binary, mode, "0.172.0");
        let mut options = RunOptions::new(provider);
        options.cwd = Some(directory.path().to_owned());
        options.binary = Some(binary);
        Self { directory, options }
    }

    async fn launched_pids(&self) -> [i32; 2] {
        let path = self.directory.path().join("pids");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match fs::read_to_string(&path) {
                    Ok(pids) => {
                        let (provider, grandchild) = pids.trim().split_once('\n').unwrap();
                        return [provider.parse().unwrap(), grandchild.parse().unwrap()];
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => panic!("could not read fixture PID: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} fixture did not start", self.options.provider))
    }
}

fn write_provider(binary: &Path, mode: &str, version: &str) {
    fs::write(
        binary,
        format!("#!/bin/sh\nset -eu\nmode={mode}\nversion={version}\n{FAKE_PROVIDER}"),
    )
    .unwrap();
    fs::set_permissions(binary, fs::Permissions::from_mode(0o755)).unwrap();
}

async fn assert_reaped(pid: i32) {
    assert!(pid > 0);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            // Signal 0 checks for a process without sending a signal.
            if unsafe { libc::kill(pid, 0) } == -1 {
                assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("fixture PID {pid} is still present"));
}

#[tokio::test]
async fn library_run_returns_answer_and_sends_prompt_on_stdin() {
    for provider in PROVIDERS {
        let fixture = Fixture::new(provider, "success");
        let result =
            execute_with_parent_env(&fixture.options, PROMPT, Arc::new(()), pending(), || []).await;
        assert!(matches!(result.status, Status::Succeeded), "{result:?}");
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.text, "fixture answer", "{provider}");
        assert_eq!(
            result.session_id.as_deref(),
            Some("fixture-session"),
            "{provider}"
        );
        assert_eq!(
            fs::read(fixture.directory.path().join("stdin")).unwrap(),
            PROMPT.as_bytes(),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn codex_caches_versions_until_the_executable_is_touched_or_replaced() {
    let fixture = Fixture::new(Provider::Codex, "success");
    let binary = fixture.options.binary.as_ref().unwrap();
    let invocations = fixture.directory.path().join("version-invocations");
    let run = || execute_with_parent_env(&fixture.options, PROMPT, Arc::new(()), pending(), || []);
    for _ in 0..2 {
        let result = run().await;
        assert!(matches!(result.status, Status::Succeeded), "{result:?}");
        assert_eq!(result.provenance.cli.version.as_deref(), Some("0.172.0"));
    }
    assert_eq!(fs::read_to_string(&invocations).unwrap(), "probe\n");

    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::open(binary)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let result = run().await;
    assert!(matches!(result.status, Status::Succeeded), "{result:?}");
    assert_eq!(result.provenance.cli.version.as_deref(), Some("0.172.0"));
    assert_eq!(fs::read_to_string(&invocations).unwrap(), "probe\nprobe\n");

    // Keep the size and mtime equal to exercise the inode in the cache key.
    let replacement = binary.with_extension("new");
    write_provider(&replacement, "success", "0.173.0");
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(replacement, binary).unwrap();
    let result = run().await;
    assert!(matches!(result.status, Status::Succeeded), "{result:?}");
    assert_eq!(result.provenance.cli.version.as_deref(), Some("0.173.0"));
    assert_eq!(
        fs::read_to_string(&invocations).unwrap(),
        "probe\nprobe\nprobe\n"
    );
}

#[tokio::test]
async fn library_run_reports_typed_provider_failure() {
    for provider in PROVIDERS {
        let fixture = Fixture::new(provider, "fail");
        let result =
            execute_with_parent_env(&fixture.options, PROMPT, Arc::new(()), pending(), || []).await;
        assert!(matches!(result.status, Status::Failed), "{result:?}");
        let error = result.error.unwrap();
        assert_eq!(error.kind, ErrorKind::Provider, "{provider}: {error:?}");
        assert_eq!(error.provider_exit_code, Some(7), "{provider}: {error:?}");
    }
}

#[tokio::test]
async fn a_run_cancelled_before_it_starts_never_launches_the_provider() {
    for provider in PROVIDERS {
        let fixture = Fixture::new(provider, "block");
        let result =
            execute_with_parent_env(&fixture.options, PROMPT, Arc::new(()), async {}, || []).await;
        assert!(matches!(result.status, Status::Cancelled), "{result:?}");
        assert!(result.cleanup.is_none(), "{result:?}");
        assert_eq!(
            result.error.unwrap().kind,
            ErrorKind::Cancelled,
            "{provider}"
        );
        // The fixture writes this file before anything else.
        assert!(
            !fixture.directory.path().join("stdin").exists(),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn cancelling_a_codex_version_probe_stops_its_group_without_starting_the_turn() {
    let fixture = Fixture::new(Provider::Codex, "version-block");
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        execute_with_parent_env(
            &fixture.options,
            PROMPT,
            Arc::new(()),
            async {
                fixture.launched_pids().await;
            },
            || [],
        ),
    )
    .await
    .expect("cancellation did not stop the version probe promptly");
    assert!(matches!(result.status, Status::Cancelled), "{result:?}");
    assert_eq!(result.error.unwrap().kind, ErrorKind::Cancelled);
    assert!(result.provenance.cli.version.is_none());
    assert!(!fixture.directory.path().join("stdin").exists());
    let [provider_pid, grandchild_pid] = fixture.launched_pids().await;
    tokio::join!(assert_reaped(provider_pid), assert_reaped(grandchild_pid));
}

#[tokio::test]
async fn cancelling_a_library_run_stops_the_process_group_promptly() {
    for provider in PROVIDERS {
        let fixture = Fixture::new(provider, "block");
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            execute_with_parent_env(
                &fixture.options,
                PROMPT,
                Arc::new(()),
                async {
                    fixture.launched_pids().await;
                },
                || [],
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{provider} did not return promptly after cancellation"));
        assert!(matches!(result.status, Status::Cancelled), "{result:?}");
        assert_eq!(
            result.error.unwrap().kind,
            ErrorKind::Cancelled,
            "{provider}"
        );
        let [provider_pid, grandchild_pid] = fixture.launched_pids().await;
        tokio::join!(assert_reaped(provider_pid), assert_reaped(grandchild_pid));
    }
}

#[tokio::test]
async fn dropping_a_library_run_stops_the_process_group() {
    for provider in PROVIDERS {
        let fixture = Fixture::new(provider, "block");
        let [provider_pid, grandchild_pid] = {
            let run =
                execute_with_parent_env(&fixture.options, PROMPT, Arc::new(()), pending(), || []);
            tokio::select! {
                pids = fixture.launched_pids() => pids,
                result = run => panic!("run returned before it could be dropped: {result:?}"),
            }
        };
        tokio::join!(assert_reaped(provider_pid), assert_reaped(grandchild_pid));
    }
}
