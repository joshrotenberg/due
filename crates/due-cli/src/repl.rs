use std::{
    env,
    ffi::{CString, OsString},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use clap::Args;

#[derive(Debug, Args)]
pub struct ReplArgs {
    /// MCP server working directory.
    #[arg(long_help = "Pass this directory to the Due MCP server as --cwd.")]
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Named worker catalog.
    #[arg(long_help = "Pass this version-1 JSON catalog to the Due MCP server as --profiles.")]
    #[arg(long, value_name = "FILE")]
    profiles: Option<PathBuf>,
    /// mcp-repl name or path.
    #[arg(long_help = "Choose the mcp-repl executable. This takes precedence over DUE_MCP_REPL.")]
    #[arg(long, value_name = "PROGRAM")]
    mcp_repl: Option<PathBuf>,
    /// Preview the launcher command.
    #[arg(long_help = "Check executability and print the command without starting it.")]
    #[arg(long)]
    dry_run: bool,
    /// Options forwarded to mcp-repl.
    #[arg(
        long_help = "Forward these arguments to mcp-repl. Put Due launcher options first. \
        Due supplies the server command and its separator."
    )]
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
    let requested = args
        .mcp_repl
        .or_else(|| {
            env::var_os("DUE_MCP_REPL")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("mcp-repl"));
    let binary = match locate_executable(&requested) {
        Ok(path) => path,
        Err(LookupError::Missing(path)) => {
            let location = if path.is_absolute() { "" } else { " on PATH" };
            eprintln!("due repl: cannot find executable {path:?}{location}. {INSTALL}");
            return ExitCode::from(127);
        }
        Err(LookupError::Unusable(path, error)) => return start_error(&path, error),
        Err(LookupError::Check(path, error)) => {
            eprintln!("due repl: cannot check mcp-repl at {path:?}: {error}");
            return ExitCode::from(127);
        }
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

    start_error(&binary, command.exec())
}

fn validate_extra(extra: &[OsString]) -> Result<(), String> {
    let mut expects_value = false;
    for arg in extra {
        let bytes = arg.as_encoded_bytes();
        if expects_value && !bytes.starts_with(b"-") {
            expects_value = false;
            continue;
        }
        let option = bytes.splitn(2, |&byte| byte == b'=').next().unwrap();
        let reason = match option {
            b"--cwd" | b"--profiles" | b"--mcp-repl" | b"--dry-run" => {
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
            _ if bytes == b"-" || !bytes.starts_with(b"-") => Some(if bytes == b"plugin" {
                "the mcp-repl plugin subcommand runs without the Due MCP server"
            } else {
                "a positional argument would replace the Due MCP server"
            }),
            _ => None,
        };
        if let Some(reason) = reason {
            return Err(format!("cannot forward {arg:?} because {reason}"));
        }

        // A bare word can only appear as a value. Attached values consume
        // no following word.
        expects_value = matches!(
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

enum LookupError {
    Missing(PathBuf),
    Unusable(PathBuf, io::Error),
    Check(PathBuf, io::Error),
}

fn locate_executable(requested: &Path) -> Result<PathBuf, LookupError> {
    if requested.as_os_str().as_bytes().contains(&b'/') {
        return executable_path(requested);
    }
    let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut first_error = None;
    for dir in env::split_paths(&path) {
        match executable_path(&dir.join(requested)) {
            Ok(path) => return Ok(path),
            Err(LookupError::Missing(_)) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| LookupError::Missing(requested.to_owned())))
}

fn executable_path(path: &Path) -> Result<PathBuf, LookupError> {
    let path = std::path::absolute(path).map_err(|error| LookupError::Check(path.into(), error))?;
    let metadata = path.metadata().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            LookupError::Missing(path.clone())
        }
        _ => LookupError::Check(path.clone(), error),
    })?;
    if !metadata.is_file() {
        return Err(LookupError::Unusable(
            path,
            io::Error::from_raw_os_error(libc::EACCES),
        ));
    }
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| LookupError::Check(path.clone(), error.into()))?;
    // SAFETY: c_path is a valid NUL-terminated string for the duration of the call.
    if unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } != 0 {
        return Err(LookupError::Unusable(path, io::Error::last_os_error()));
    }
    Ok(path)
}

fn start_error(path: &Path, error: io::Error) -> ExitCode {
    eprintln!("due repl: found mcp-repl at {path:?} but could not start it: {error}");
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => ExitCode::from(127),
        _ if error.raw_os_error() == Some(libc::ENOEXEC) => ExitCode::from(127),
        _ => ExitCode::FAILURE,
    }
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
