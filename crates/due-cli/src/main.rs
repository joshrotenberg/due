mod build_info;
mod cli;
mod contracts;
mod editor;
mod help;
#[cfg(feature = "mcp-stdio")]
mod mcp;
#[cfg(feature = "pilot")]
mod pilot;
mod plugin;
mod profiles;
#[cfg(feature = "recall")]
mod recall;
#[cfg(all(unix, feature = "mcp-stdio"))]
mod repl;
mod request;
use due::result;
mod result_file;
#[cfg(feature = "rpc")]
mod rpc;
mod session;
#[cfg(feature = "rpc")]
mod session_profile;
mod skills;
mod telemetry;
mod trace_summary;

use std::{
    io::{self, Write},
    process::ExitCode,
    time::{Duration, Instant},
};

use due_core::oneshot::{self, RunObserver, RunOptions};
use due_core::types::MAX_INPUT;

use cli::{Command, Output, PromptSource, Provider, RunArgs, RunCommand, TraceFormat};
use result::{RunError, RunResult};

fn managed_settings_path() -> Option<std::path::PathBuf> {
    oneshot::managed_settings_path()
}

#[tokio::main]
async fn main() -> ExitCode {
    match cli::parse().command {
        #[cfg(feature = "rpc")]
        Command::Rpc => rpc::execute().await,
        Command::Run(run) => run_command(*run).await,
        Command::Session(args) => session::execute(&args),
        #[cfg(feature = "pilot")]
        Command::Pilot(args) => pilot::execute(&args),
        #[cfg(feature = "recall")]
        Command::Recall(args) => recall::execute(args),
        #[cfg(feature = "mcp-stdio")]
        Command::Mcp(args) => mcp::execute(args).await,
        #[cfg(all(unix, feature = "mcp-stdio"))]
        Command::Repl(args) => repl::execute(args),
        Command::Plugin(args) => plugin::execute(args).await,
        Command::Skills(args) => skills::execute(&args),
        Command::Schema(args) => contracts::execute(&args),
        Command::Trace(args) => trace_summary::execute(&args),
        Command::BuildInfo(args) => build_info::execute(&args),
    }
}

async fn run_command(mut input: RunCommand) -> ExitCode {
    if input.list_profiles {
        return list_profiles(input.output);
    }
    let mut start = Instant::now();
    let reservation = input
        .result_file
        .take()
        .as_deref()
        .map(|path| {
            result_file::Reservation::new(path).map_err(|error| {
                RunError::invalid(format!("create result file {}: {error}", path.display()))
            })
        })
        .transpose();
    let correlation_id = input.correlation_id.take();
    let invalid_correlation = correlation_id
        .as_deref()
        .is_some_and(|id| !(1..=256).contains(&id.len()) || id.chars().any(char::is_control));
    let explicit_schema = input.schema.is_some();
    let trace_json = input.trace == Some(TraceFormat::Json);
    let editor_json = input.editor && trace_json;
    let mut output = RunOutput {
        format: input.output,
        reservation: None,
        correlation_id: correlation_id.filter(|_| !invalid_correlation),
        trace_json,
    };
    let reject = |error| {
        let mut result = RunResult::rejected(error);
        if explicit_schema {
            result = result.with_schema_requested(true);
        }
        result.duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        result
    };
    output.reservation = match reservation {
        Ok(reservation) => reservation,
        Err(error) => {
            let mut result = reject(error);
            return finish_intake(&output, &mut result, editor_json, input.provider);
        }
    };
    let mut intake_provider = input.provider;
    let env_source = if input.env.is_empty() {
        "request field env"
    } else {
        "--env on the command line"
    };
    let net_source = if input.net {
        "--net on the command line"
    } else {
        "request field net"
    };
    let resolved = if invalid_correlation {
        Err(RunError::invalid(
            "--correlation-id must contain 1 to 256 UTF-8 bytes without control characters",
        ))
    } else {
        request::resolve(input, &mut intake_provider)
    };
    let (run, options) = match resolved.and_then(|run| {
        let mut options = run.execution_options();
        options.managed_settings = managed_settings_path();
        options
            .validate_net()
            .map_err(|error| RunError::invalid(format!("{net_source}: {}", error.message)))?;
        options
            .validate_env()
            .map_err(|error| RunError::invalid(format!("{env_source}: {}", error.message)))?;
        Ok((run, options))
    }) {
        Ok(resolved) => resolved,
        Err(error) => {
            let mut result = reject(error);
            return finish_intake(&output, &mut result, editor_json, intake_provider);
        }
    };
    let (progress, guard) = match telemetry::start(&run) {
        Ok(tracing) => tracing,
        Err(error) => {
            let mut result = RunResult::new(run.provider)
                .with_requested(run.model.as_deref(), run.effort)
                .with_schema_requested(run.schema.is_some())
                .fail(error);
            result.duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            return finish_intake(&output, &mut result, editor_json, Some(run.provider));
        }
    };
    let mut edited: Option<editor::PromptFile> = None;
    let mut editor_cancel = None;
    let editor_prompt = if let PromptSource::Editor(initial) = &run.prompt {
        let prompt = async {
            editor::preflight(&options).await?;
            let cancel = shutdown_signal().map_err(|error| {
                Box::new(
                    RunResult::new(run.provider)
                        .fail(RunError::io("register shutdown signals", error)),
                )
            })?;
            let cancel = editor_cancel.insert(Box::pin(cancel));
            editor::read(initial.as_deref(), cancel.as_mut(), &mut edited)
                .await
                .map_err(|error| Box::new(RunResult::new(run.provider).fail(error)))
        }
        .await;
        start = Instant::now();
        Some(prompt)
    } else {
        None
    };
    progress.started(&run, output.correlation_id.as_deref());
    let editor_failed = editor_prompt.as_ref().is_some_and(Result::is_err);
    let instructions = run.instructions.as_deref();
    let instructions_bytes = instructions.map(str::len);
    let prompt = editor_prompt
        .unwrap_or_else(|| {
            prepare_prompt(&run, &options)
                .map_err(|error| Box::new(RunResult::new(run.provider).fail(error)))
        })
        .and_then(|prompt| {
            compose_prompt(prompt, instructions)
                .map_err(|error| Box::new(RunResult::new(run.provider).fail(error)))
        });
    let mut result = match prompt {
        Ok(prompt) => {
            progress.prompt_ready(prompt.len(), instructions_bytes);
            let period = run.trace_interval.unwrap_or(Duration::from_secs(5));
            // Input may have blocked since duration parsing. Check again at the
            // actual scheduling boundary instead of overflowing Instant::add.
            match tokio::time::Instant::now().checked_add(period) {
                None => RunResult::new(run.provider).fail(RunError::invalid(
                    "trace interval exceeds this platform's scheduling range",
                )),
                Some(heartbeat_start) => match editor_cancel
                    .map_or_else(|| shutdown_signal().map(Box::pin), Ok)
                {
                    Err(error) => RunResult::new(run.provider)
                        .fail(RunError::io("register shutdown signals", error)),
                    Ok(mut cancel) => 'execution: {
                        if edited.is_some()
                            && tokio::select! {
                                biased;
                                _ = &mut cancel => true,
                                _ = std::future::ready(()) => false,
                            }
                        {
                            progress.phase("cancel_requested");
                            break 'execution RunResult::new(run.provider).fail(RunError::new(
                                result::ErrorKind::Cancelled,
                                "run cancelled before provider startup",
                            ));
                        }
                        let execution = oneshot::execute(
                            &options,
                            &prompt,
                            std::sync::Arc::new(progress.clone()),
                            async {
                                // Await the wrappers' cancellation cleanup before reporting exit 130.
                                cancel.await;
                                progress.phase("cancel_requested");
                            },
                        );
                        tokio::pin!(execution);
                        let mut heartbeat = tokio::time::interval_at(heartbeat_start, period);
                        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            tokio::select! {
                                result = &mut execution => break result,
                                _ = heartbeat.tick(), if progress.enabled() => progress.heartbeat(),
                            }
                        }
                    }
                },
            }
        }
        Err(result) => *result,
    };
    result = result
        .with_requested(run.model.as_deref(), run.effort)
        .with_schema_requested(run.schema.is_some());
    result.duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    result.run_id = progress.run_id().map(str::to_owned);
    if let Some(plan) = &mut result.invocation {
        plan.profile = run.profile;
        plan.instructions_bytes = instructions_bytes;
        if let Some(env) = &plan.env {
            progress.environment_warnings(env, false);
        }
    }
    progress.finished(&result);
    if let Some(guard) = guard {
        result.trace = Some(guard.finish());
    }
    let exit = if editor_failed {
        finish_intake(&output, &mut result, editor_json, Some(run.provider))
    } else {
        finish_output(
            &output,
            &mut result,
            run.trace.is_none() || !progress.enabled(),
        )
    };
    if exit != ExitCode::SUCCESS
        && let Some(file) = edited
    {
        file.save(editor_json);
    }
    exit
}

fn list_profiles(format: Output) -> ExitCode {
    let listing = profiles::directory().and_then(|dir| {
        let names = profiles::list(&dir).map_err(|error| {
            RunError::invalid(format!(
                "cannot list profiles in {}: {error}",
                dir.display()
            ))
        })?;
        Ok((dir, names))
    });
    let (dir, names) = match listing {
        Ok(listing) => listing,
        Err(error) => {
            let output = RunOutput {
                format,
                reservation: None,
                correlation_id: None,
                trace_json: false,
            };
            return finish_output(&output, &mut RunResult::rejected(error), true);
        }
    };
    let write_listing = || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        match format {
            Output::Text => {
                writeln!(stdout, "{}", dir.display())?;
                for name in names {
                    writeln!(stdout, "{name}")?;
                }
            }
            Output::Json => {
                let listing = serde_json::json!({"dir": dir.to_string_lossy(), "profiles": names});
                serde_json::to_writer(&mut stdout, &listing)?;
                writeln!(stdout)?;
            }
        }
        stdout.flush()
    };
    match write_listing() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if error.kind() != io::ErrorKind::BrokenPipe {
                editor::write_stderr_notice(format!("due: failed to write output: {error}"));
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(unix)]
fn shutdown_signal() -> io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};

    // Register before spawning: failure must not leave a running provider
    // without a usable cancellation handler.
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    Ok(async move {
        tokio::select! {
            Some(()) = interrupt.recv() => {},
            Some(()) = terminate.recv() => {},
            Some(()) = hangup.recv() => {},
            // A closed receiver is not a shutdown request.
            else => std::future::pending::<()>().await,
        }
    })
}

#[cfg(windows)]
fn shutdown_signal() -> io::Result<impl std::future::Future<Output = ()>> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        if interrupt.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    })
}

struct RunOutput {
    format: Output,
    reservation: Option<result_file::Reservation>,
    correlation_id: Option<String>,
    trace_json: bool,
}

fn finish_output(output: &RunOutput, result: &mut RunResult, diagnostics: bool) -> ExitCode {
    result.correlation_id.clone_from(&output.correlation_id);
    let json = if output.format == Output::Json || output.reservation.is_some() {
        serde_json::to_vec(result).map(|mut bytes| {
            bytes.push(b'\n');
            bytes
        })
    } else {
        Ok(Vec::new())
    };
    // Publish the file before writing stdout, which may be closed or stalled.
    let file_error = output.reservation.as_ref().and_then(|reservation| {
        json.as_deref()
            .map_err(ToString::to_string)
            .and_then(|bytes| {
                reservation
                    .publish(bytes)
                    .map_err(|error| error.to_string())
            })
            .err()
            .map(|error| {
                format!(
                    "failed to write result file {}: {error}",
                    reservation.path().display()
                )
            })
    });
    if let Some(message) = &file_error {
        let notice = if output.trace_json {
            serde_json::json!({
                "event": "result_file_error",
                "message": message,
            })
            .to_string()
        } else {
            format!("due: {message}")
        };
        editor::write_stderr_notice(notice);
    }
    let stdout = render(output.format, result, json, diagnostics);
    if file_error.is_some() {
        return ExitCode::from(1);
    }
    if let Err(error) = stdout {
        if error.kind() != io::ErrorKind::BrokenPipe && diagnostics {
            let _ = writeln!(io::stderr().lock(), "due: failed to write output: {error}");
        }
        return ExitCode::from(1);
    }
    ExitCode::from(result.exit_code())
}

fn finish_intake(
    output: &RunOutput,
    result: &mut RunResult,
    editor_json: bool,
    provider: Option<Provider>,
) -> ExitCode {
    let exit = finish_output(output, result, !output.trace_json);
    if output.trace_json
        && let Some(error) = &result.error
    {
        let notice = if editor_json {
            serde_json::json!({"event": "editor_run_error", "message": error.message})
        } else {
            let mut notice = serde_json::json!({
                "schema_version": 1,
                "event": "run_error",
                "timestamp_ms": telemetry::timestamp_ms(),
                "elapsed_ms": result.duration_ms,
                "exit_code": result.exit_code(),
                "error_kind": error.kind,
                "message": error.message,
            });
            if let Some(provider) = provider {
                notice["provider"] = serde_json::json!(provider);
            }
            notice
        };
        editor::write_notice(notice);
    }
    exit
}

fn prepare_prompt(run: &RunArgs, options: &RunOptions) -> Result<String, RunError> {
    // Reject conflicting provider flags before reading a prompt from stdin.
    options.validate_native_args()?;
    let prompt = match &run.prompt {
        PromptSource::Text(prompt) => prompt.clone(),
        PromptSource::Stdin => io::read_to_string(io::stdin())
            .map_err(|e| RunError::io("read prompt from stdin", e))?,
        PromptSource::Editor(_) => unreachable!("the editor prompt is prepared before execution"),
    };
    if prompt.trim().is_empty() {
        return Err(RunError::invalid("prompt must not be empty"));
    }
    Ok(prompt)
}

fn compose_prompt(prompt: String, instructions: Option<&str>) -> Result<String, RunError> {
    let Some(instructions) = instructions else {
        return Ok(prompt);
    };
    if prompt.len() > MAX_INPUT {
        return Err(RunError::invalid("prompt must be at most 1 MiB"));
    }
    const SEPARATOR: &str = "\n\n";
    if instructions.len() + SEPARATOR.len() + prompt.len() > MAX_INPUT {
        return Err(RunError::invalid(
            "combined instructions and prompt must be at most 1 MiB",
        ));
    }
    Ok(format!("{instructions}{SEPARATOR}{prompt}"))
}

fn render(
    output: Output,
    result: &RunResult,
    json: Result<Vec<u8>, serde_json::Error>,
    diagnostics: bool,
) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    match output {
        Output::Json => stdout.write_all(&json?)?,
        Output::Text => {
            if let Some(invocation) = &result.invocation {
                writeln!(stdout, "cwd: {}", invocation.cwd.display())?;
                if let Some(profile) = &invocation.profile {
                    writeln!(stdout, "profile: {profile}")?;
                }
                if let Some(access) = result.access {
                    writeln!(stdout, "access: {}", access.as_str())?;
                }
                if result.net {
                    writeln!(stdout, "net: true")?;
                }
                if let Some(note) = result.net_note {
                    writeln!(stdout, "{note}")?;
                }
                if let Some(env) = &invocation.env {
                    writeln!(
                        stdout,
                        "env: {} set, {} removed, {} passed, {} not set (details in JSON output)",
                        env.set.len(),
                        env.removed.len(),
                        env.passed.len(),
                        env.not_set.len(),
                    )?;
                }
                for file in &result.deny_files {
                    writeln!(stdout, "{file}")?;
                }
                let args = invocation
                    .args
                    .iter()
                    .map(|arg| shell_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                writeln!(
                    stdout,
                    "command: {} {args}",
                    shell_quote(&invocation.binary.to_string_lossy())
                )?;
                writeln!(
                    stdout,
                    "stdin: {} bytes (prompt omitted)",
                    invocation.stdin_bytes
                )?;
                if let Some(bytes) = invocation.instructions_bytes {
                    writeln!(stdout, "instructions: {bytes} bytes")?;
                }
            } else if result.error.is_none() {
                write!(stdout, "{}", result.text)?;
                if !result.text.ends_with('\n') {
                    writeln!(stdout)?;
                }
            }
        }
    }
    stdout.flush()?;
    drop(stdout);
    // Deliver the result independently of diagnostics: a closed stderr must
    // neither suppress stdout nor replace the run's exit status.
    if diagnostics {
        let _ = write_diagnostics(result);
    }
    Ok(())
}

fn write_diagnostics(result: &RunResult) -> io::Result<()> {
    // Native diagnostics can contain prompt or tool content. Stderr tracing
    // deliberately emits only safe progress; JSON stdout retains error details.
    let mut stderr = io::stderr().lock();
    if !result.diagnostics.is_empty() {
        write!(stderr, "{}", result.diagnostics)?;
        if !result.diagnostics.ends_with('\n') {
            writeln!(stderr)?;
        }
    }
    if let Some(error) = &result.error
        && error.message.trim() != result.diagnostics.trim()
    {
        writeln!(stderr, "due: {}", error.message)?;
    }
    Ok(())
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_-./:=,".contains(ch))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}
