use std::io::{self, Read};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Subcommand};
use due_pilot::{Answer, Driver, Error, Machine, Pilot, Provider, Roots, Start, TurnEnd};
use serde_json::{Value, json};

use crate::cli::Output;

const CODEX_WARNING: &str = "A piloted Codex is not sandboxed the way a headless child is. It loads everything in ~/.codex/config.toml, including MCP servers and profiles, and loads user allow rules. MCP servers and commands allowed by those rules run outside the sandbox.";

#[derive(Debug, Args)]
#[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
pub struct PilotArgs {
    /// Human-readable text or JSON for start, say, wait, list and stop
    #[arg(
        long,
        value_enum,
        default_value = "text",
        global = true,
        help_heading = "Output"
    )]
    output: Output,

    #[command(subcommand)]
    command: PilotCommand,
}

#[derive(Debug, Subcommand)]
enum PilotCommand {
    /// Start a Claude Code or Codex TUI in the current directory
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Start {
        #[arg(value_name = "PROVIDER")]
        provider: Provider,
        /// Resume a session by ID or unique prefix
        #[arg(short = 'r', value_name = "ID")]
        resume: Option<String>,
        /// Allow the provider to edit the working directory
        #[arg(long)]
        edit: bool,
        /// Allow network access for the provider's commands
        #[arg(long)]
        net: bool,
        /// Let Claude ask for permission
        #[arg(long)]
        manual: bool,
        /// Provider model
        #[arg(short = 'm', value_name = "MODEL")]
        model: Option<String>,
        /// Provider effort (default medium)
        #[arg(short = 'e', value_name = "EFFORT")]
        effort: Option<String>,
        /// Pass a caller environment variable through the access filter. Repeat for more names.
        #[arg(long, value_name = "NAME")]
        env: Vec<String>,
    },
    /// Send a prompt and print its answer
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Say {
        /// Limit the wait after sending, leaving the turn running.
        #[arg(long, value_name = "DURATION", value_parser = crate::session::parse_timeout)]
        timeout: Option<Duration>,
        /// Prompt words. Reads stdin when omitted.
        #[arg(value_name = "PROMPT")]
        prompt: Vec<String>,
    },
    /// Print the answer to the last prompt sent by say
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Wait {
        /// Give up after a duration such as 30s or 5m. Use 0s to check once.
        #[arg(long, value_name = "DURATION", value_parser = crate::session::parse_timeout)]
        timeout: Option<Duration>,
    },
    /// Print the pane's screen
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Screen,
    /// Send tmux keys and print the resulting screen
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Key {
        #[arg(value_name = "KEY", required = true)]
        keys: Vec<String>,
    },
    /// Attach a read-only terminal
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Watch,
    /// Attach a terminal with the keyboard
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Take,
    /// Stop the TUI and its tmux server
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    Stop,
    /// List pilots in all working directories
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::PILOT)]
    List,
}

pub fn execute(args: &PilotArgs) -> ExitCode {
    match run(args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let structured = matches!(
                args.command,
                PilotCommand::Start { .. }
                    | PilotCommand::Say { .. }
                    | PilotCommand::Wait { .. }
                    | PilotCommand::Stop
                    | PilotCommand::List
            );
            render_error(&error, args.output == Output::Json && structured);
            ExitCode::from(match error {
                Error::Usage(_) => 2,
                Error::Refused { .. } => 3,
                Error::NotFound(_) => 127,
                _ => 1,
            })
        }
    }
}

fn run(args: &PilotArgs) -> Result<u8, Error> {
    let driver = Driver::new(Roots::from_env(), &Machine, &std::env::current_dir()?)?;
    let json = args.output == Output::Json;
    if json
        && matches!(
            args.command,
            PilotCommand::Screen
                | PilotCommand::Key { .. }
                | PilotCommand::Watch
                | PilotCommand::Take
        )
    {
        return Err(Error::Usage(
            "--output json is supported for start, say, wait, list and stop.".into(),
        ));
    }
    match &args.command {
        PilotCommand::Start {
            provider,
            resume,
            edit,
            net,
            manual,
            model,
            effort,
            env,
        } => {
            if *manual && *provider == Provider::Codex {
                return Err(Error::Usage(
                    "--manual is only supported for Claude.".into(),
                ));
            }
            let (pilot, env) = driver.start_with_env_observer(
                &Start {
                    provider: *provider,
                    resume: resume.clone(),
                    edit: *edit,
                    net: *net,
                    manual: *manual,
                    model: model.clone(),
                    effort: effort.clone(),
                    env: env.clone(),
                },
                |env| {
                    if !json {
                        crate::telemetry::write_env_warnings(env, true);
                    }
                },
            )?;
            if json {
                let mut result = pilot_json(&pilot);
                result["outcome"] = "ok".into();
                result["env"] = json!(env);
                if *provider == Provider::Codex {
                    result["warning"] = CODEX_WARNING.into();
                }
                println!("{result}");
            } else {
                if *provider == Provider::Codex {
                    eprintln!("[pilot: {CODEX_WARNING}]");
                }
                if *net {
                    eprintln!("[pilot: --net allows commands to reach any host.]");
                }
                match &pilot.session_id {
                    Some(id) => println!("[session {id}]"),
                    None => println!("[session id known after the first prompt]"),
                }
                println!(
                    "[watch: due pilot watch]\n[take over: due pilot take. C-b d hands back the keyboard.]"
                );
            }
        }
        PilotCommand::Say { prompt, timeout } => {
            let mut text = prompt.join(" ");
            if prompt.is_empty() {
                io::stdin().read_to_string(&mut text)?;
            }
            let offset = (!json).then(crate::session::local_offset);
            let answer = driver.say_with(&text, *timeout, |item| {
                if let Some(offset) = offset {
                    match item {
                        due_session::Item::Event(event) => {
                            if let Some(line) = crate::session::event_line(event, offset, None) {
                                eprintln!("{line}");
                            }
                        }
                        due_session::Item::Quiet { idle, turn } => eprintln!(
                            "[turn {turn} quiet for {}s. Check due pilot screen.]",
                            idle.as_secs()
                        ),
                        _ => {}
                    }
                }
            })?;
            return Ok(render_answer(&answer, json));
        }
        PilotCommand::Wait { timeout } => return Ok(render_answer(&driver.wait(*timeout)?, json)),
        PilotCommand::Screen => println!("{}", driver.screen()?.text),
        PilotCommand::Key { keys } => println!("{}", driver.key(keys)?.text),
        PilotCommand::Watch => driver.watch()?,
        PilotCommand::Take => driver.take()?,
        PilotCommand::Stop => {
            let stopped = driver.stop()?;
            if json {
                println!(
                    "{}",
                    json!({ "outcome": "ok", "session_id": stopped.session_id, "already_gone": stopped.already_gone })
                );
            } else if stopped.already_gone {
                println!("[tmux server was already gone]");
            } else if let Some(id) = stopped.session_id {
                println!("[stopped session {id}]");
            }
        }
        PilotCommand::List => {
            let pilots = driver.list()?;
            if json {
                let rows: Vec<_> = pilots.iter().map(pilot_json).collect();
                println!("{}", json!({ "outcome": "ok", "pilots": rows }));
            } else {
                for pilot in pilots {
                    let state = pilot.state.name().replace('-', " ");
                    if let Some(problem) = &pilot.problem {
                        println!("{}\t{state}\t{problem}", pilot.state_dir.display());
                        continue;
                    }
                    let keyboard = if pilot.state == due_pilot::State::NotRunning {
                        "-".into()
                    } else if pilot.taken {
                        "a person has the keyboard".into()
                    } else if pilot.watching > 0 {
                        format!("{} watching", pilot.watching)
                    } else {
                        "unattended".into()
                    };
                    println!(
                        "{}\t{}\t{}\t{state}\t{keyboard}",
                        pilot
                            .cwd
                            .as_deref()
                            .and_then(|cwd| cwd.to_str())
                            .unwrap_or("?"),
                        pilot.provider.map_or("?", Provider::name),
                        pilot.session_id.as_deref().unwrap_or("no session yet")
                    );
                }
            }
        }
    }
    Ok(0)
}

fn pilot_json(pilot: &Pilot) -> Value {
    json!({
        "session_id": pilot.session_id,
        "cwd": pilot.cwd,
        "provider": pilot.provider.map(Provider::name),
        "file": pilot.file,
        "owner": pilot.owner,
        "state": pilot.state.name(),
        "taken": pilot.taken,
        "watching": pilot.watching,
        "state_dir": pilot.state_dir,
        "problem": pilot.problem,
    })
}

fn render_answer(answer: &Answer, json: bool) -> u8 {
    if json {
        println!(
            "{}",
            json!({
                "outcome": "ok", "session_id": answer.session_id, "provider": answer.provider.name(),
                "text": answer.text, "end": answer.end.name(), "took_s": answer.took_s,
            })
        );
    } else {
        if let Some(text) = &answer.text {
            println!("{text}");
        }
        if let Some(id) = &answer.session_id {
            eprintln!("[session {id}]");
        }
        eprintln!("[end {}]", answer.end.name());
    }
    match answer.end {
        TurnEnd::Ended => 0,
        TurnEnd::Open => 124,
        // The last two, and any outcome a later library version adds.
        _ => 1,
    }
}

fn render_error(error: &Error, json: bool) {
    if let Error::Refused {
        reason,
        session_id,
        holder,
        matches,
        ..
    } = error
    {
        if json {
            let mut result = json!({
                "outcome": "refused", "reason": reason.name(), "message": error.to_string(),
                "session_id": session_id,
            });
            if let Some(holder) = holder {
                result["holder"] = json!({ "kind": holder.kind, "pid": holder.pid });
            }
            if let Some(matches) = matches {
                result["matches"] = json!({
                    "count": matches.len(),
                    "session_ids": matches.iter().take(5).collect::<Vec<_>>()
                });
            }
            println!("{result}");
        } else {
            eprintln!("due pilot: refused ({}): {error}", reason.name());
        }
    } else if json {
        println!(
            "{}",
            json!({ "outcome": "failed", "message": error.to_string() })
        );
    } else {
        eprintln!("due pilot: {error}");
    }
}
