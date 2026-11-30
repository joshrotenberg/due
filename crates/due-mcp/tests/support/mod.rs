// The server reads its homes from the process environment. Run the selected
// test in a fresh process so parallel tests never change each other's homes.
pub fn in_temp_home() -> bool {
    let thread = std::thread::current();
    let name = thread.name().expect("test thread has a name");
    if std::env::var("DUE_MCP_ISOLATED_TEST").as_deref() == Ok(name) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("USERPROFILE", home.path())
        .env("CODEX_HOME", home.path().join(".codex"))
        .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
        .env("DUE_MCP_ISOLATED_TEST", name)
        .current_dir(home.path())
        .status()
        .unwrap();
    assert!(status.success(), "isolated test failed: {name}");
    false
}
