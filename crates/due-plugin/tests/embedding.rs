#![cfg(unix)]

use std::{future::Pending, io, path::Path};

use due_plugin::{Host, InstallOptions, install};
use serde_json::json;

#[tokio::test]
async fn host_can_plan_without_the_due_executable_or_host_registration() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("managed");
    let due_binary = Path::new("/example/bin/due");
    let options = InstallOptions {
        dry_run: true,
        mcp: false,
        hook: false,
        host: Host::Claude,
        install_dir: Some(target.clone()),
        claude_bin: Some("/bin/sh".into()),
        codex_bin: None,
        due_binary: due_binary.into(),
        cli_version: "test-client-version".into(),
    };

    let report = install(&options, || -> io::Result<Pending<()>> {
        panic!("dry run must not register cancellation");
    })
    .await;
    let receipt = serde_json::to_value(report).unwrap();
    assert_eq!(receipt["status"], "planned", "{receipt}");
    assert_eq!(receipt["schema_version"], 1);
    assert_eq!(receipt["cli_version"], "test-client-version");
    assert_eq!(receipt["plan"]["binary"], json!(due_binary));
    assert_eq!(receipt["files_written"], json!([]));
    assert_eq!(receipt["completed_steps"], json!([]));
    assert!(!target.exists());
}

#[test]
fn status_error_keeps_the_bundled_base_version() {
    let status = due_plugin::StatusReport::not_ready("embedding-client", None);
    let report = serde_json::to_value(status).unwrap();
    assert_eq!(report["bundled_version"], env!("CARGO_PKG_VERSION"));
    assert!(report["expected_version"].is_null());
}

#[tokio::test]
async fn skills_only_status_can_compute_the_expected_version_without_a_binary_path() {
    let temp = tempfile::tempdir().unwrap();
    let args = due_plugin::StatusOptions {
        dry_run: true,
        host: Host::Claude,
        install_dir: Some(temp.path().join("managed")),
        claude_bin: Some("/bin/sh".into()),
        codex_bin: None,
        due_binary: None,
        cli_version: "embedding-client".into(),
    };
    let report = due_plugin::status(&args, || -> io::Result<Pending<()>> {
        panic!("dry run must not register cancellation");
    })
    .await;
    assert_eq!(report.bundled_version, env!("CARGO_PKG_VERSION"));
    assert!(
        report
            .expected_version
            .unwrap()
            .starts_with(concat!(env!("CARGO_PKG_VERSION"), "+due."))
    );
}
