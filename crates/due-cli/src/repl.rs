use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use clap::Args;

#[derive(Debug, Args)]
pub struct ReplArgs {
    /// Working directory for the Due MCP server.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Named worker catalog for the Due MCP server.
    #[arg(long, value_name = "FILE")]
    profiles: Option<PathBuf>,
    /// Override the path to the mcp-repl executable.
    #[arg(long, value_name = "PATH")]
    mcp_repl: Option<PathBuf>,
    /// Print the command without running it.
    #[arg(long)]
    dry_run: bool,
    /// Arguments passed to mcp-repl. Put Due options first.
    #[arg(
        value_name = "MCP_REPL_ARGS",
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    extra: Vec<OsString>,
}

const INSTALL: &str = "mcp-repl is a separate program. Install it with `cargo install mcp-repl` or see its README for other install methods.";

pub fn execute(args: ReplArgs) -> ExitCode {
    if let Err(error) = validate_extra(&args.extra) {
        eprintln!("due repl: {error}");
        return ExitCode::from(2);
    }
    let server = match server_args(args.cwd, args.profiles) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("due repl: cannot build server command: {error}");
            return if error.kind() == io::ErrorKind::InvalidInput {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            };
        }
    };
    let override_path = args.mcp_repl.or_else(|| {
        env::var_os("DUE_MCP_REPL")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let binary = match override_path.as_deref() {
        Some(path) => executable_path(path),
        None => default_binary(),
    };
    let Some(binary) = binary else {
        let requested =
            override_path.map_or_else(|| "mcp-repl on PATH".into(), |path| format!("{path:?}"));
        eprintln!("due repl: cannot find executable {requested}. {INSTALL}");
        return ExitCode::from(127);
    };

    let mut command = Command::new(&binary);
    command.args(args.extra).arg("--").args(server);
    if args.dry_run {
        return match print_command(&command) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("due repl: cannot print command: {error}");
                ExitCode::FAILURE
            }
        };
    }

    let error = launch(&mut command);
    if error.kind() == io::ErrorKind::NotFound {
        eprintln!("due repl: cannot launch {binary:?}: {error}. {INSTALL}");
        ExitCode::from(127)
    } else {
        eprintln!("due repl: cannot launch {binary:?}: {error}");
        ExitCode::FAILURE
    }
}

fn validate_extra(extra: &[OsString]) -> Result<(), String> {
    let mut expects_value = false;
    for arg in extra {
        let bytes = arg.as_encoded_bytes();
        let option = bytes.splitn(2, |&byte| byte == b'=').next().unwrap();
        let reason = match option {
            b"--cwd" | b"--profiles" | b"--mcp-repl" | b"--dry-run" if !expects_value => {
                Some("launcher options must come before the arguments forwarded to mcp-repl")
            }
            b"--" if bytes == b"--" => Some("due repl supplies the server separator"),
            b"--demo" | b"--http" | b"--server" => Some("due repl selects the Due MCP server"),
            b"--config" => Some("due repl uses the default mcp-repl configuration"),
            b"--scan" | b"--list-servers" | b"--login" | b"--logout" | b"--completions"
            | b"--man" | b"--help" | b"--version" => {
                Some("this mode runs without the Due MCP server")
            }
            _ if bytes.starts_with(b"-h") || bytes.starts_with(b"-V") => {
                Some("this mode runs without the Due MCP server")
            }
            _ if !expects_value && (bytes == b"-" || !bytes.starts_with(b"-")) => {
                Some(if bytes == b"plugin" {
                    "the mcp-repl plugin subcommand runs without the Due MCP server"
                } else {
                    "a positional argument would replace the Due MCP server"
                })
            }
            _ => None,
        };
        if let Some(reason) = reason {
            return Err(format!("cannot forward {arg:?} because {reason}"));
        }

        // A bare word can only appear as a value. Attached values consume
        // no following word.
        expects_value = !expects_value
            && matches!(
                bytes,
                b"-e"
                    | b"--exec"
                    | b"--protocol"
                    | b"--color"
                    | b"--bearer"
                    | b"--bearer-fd"
                    | b"--host-input-fd"
                    | b"--host-input-timeout"
                    | b"--header"
                    | b"--oauth"
                    | b"--oauth-scope"
                    | b"--oauth-client-id-metadata-document"
                    | b"--oauth-authorization-server"
                    | b"--max-output"
                    | b"--output-dir"
                    | b"--schema-contract"
                    | b"--schema-mode"
                    | b"--allow-tool"
                    | b"--deny-tool"
                    | b"--sampling"
                    | b"--elicitation"
                    | b"--timeout"
            );
    }
    Ok(())
}

fn server_args(cwd: Option<PathBuf>, profiles: Option<PathBuf>) -> io::Result<Vec<OsString>> {
    let due = env::current_exe()?;
    require_utf8(&due, "Due executable path")?;
    let mut args = vec![due.into_os_string(), "mcp".into()];
    for (option, path) in [("--cwd", cwd), ("--profiles", profiles)] {
        if let Some(path) = path {
            require_utf8(&path, option)?;
            let path = std::path::absolute(path)?;
            require_utf8(&path, option)?;
            args.extend([option.into(), path.into_os_string()]);
        }
    }
    Ok(args)
}

fn require_utf8(path: &Path, label: &str) -> io::Result<()> {
    if path.to_str().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} must be valid UTF-8 for mcp-repl (got {path:?})"),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn default_binary() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).find_map(|dir| executable_path(&dir.join("mcp-repl")))
}

#[cfg(not(unix))]
fn default_binary() -> Option<PathBuf> {
    Some(PathBuf::from("mcp-repl"))
}

#[cfg(unix)]
fn executable_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = std::path::absolute(path).ok()?;
    if !path.is_file() {
        return None;
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: c_path is a valid NUL-terminated string for the duration of the call.
    (unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0).then_some(path)
}

#[cfg(not(unix))]
fn executable_path(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    path.is_file().then_some(path)
}

fn print_command(command: &Command) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for (index, arg) in std::iter::once(command.get_program())
        .chain(command.get_args())
        .enumerate()
    {
        if index > 0 {
            stdout.write_all(b" ")?;
        }
        stdout.write_all(b"'")?;
        for (index, part) in arg
            .as_encoded_bytes()
            .split(|&byte| byte == b'\'')
            .enumerate()
        {
            if index > 0 {
                stdout.write_all(b"'\\''")?;
            }
            stdout.write_all(part)?;
        }
        stdout.write_all(b"'")?;
    }
    writeln!(stdout)?;
    stdout.flush()
}

#[cfg(unix)]
fn launch(command: &mut Command) -> io::Error {
    use std::os::unix::process::CommandExt;
    command.exec()
}

#[cfg(not(unix))]
fn launch(command: &mut Command) -> io::Error {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => error,
    }
}
