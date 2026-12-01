use std::process::Command;

/// Start a fixture outside any worker nesting inherited by the test binary.
///
/// `CODEX_HOME` names a directory that does not exist, so a Codex run never
/// looks for its rollout in the real Codex home. Tests that need rollouts
/// set their own.
pub fn due_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
    command
        .env_remove("DUE_WORKER_DEPTH")
        .env_remove("DUE_MAX_WORKER_DEPTH")
        .env(
            "CODEX_HOME",
            std::env::temp_dir().join(format!("due-test-absent-codex-home-{}", std::process::id())),
        );
    command
}
