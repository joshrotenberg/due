use std::process::Command;

/// Start a fixture outside any worker nesting inherited by the test binary.
pub fn due_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
    command
        .env_remove("DUE_WORKER_DEPTH")
        .env_remove("DUE_MAX_WORKER_DEPTH");
    command
}
