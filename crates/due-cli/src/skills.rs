//! Offline skill discovery. All instructions ship inside the installed binary.

use std::{
    io::{self, Write},
    process::ExitCode,
};

use serde_json::json;

use crate::cli::{Output, SkillsArgs, SkillsCommand};

fn metadata(file: &due_skills::SkillFile) -> serde_json::Value {
    json!({"name": file.name(), "path": file.path(), "description": file.description(), "kind": file.kind})
}

pub fn execute(args: &SkillsArgs) -> ExitCode {
    let mut stdout = io::stdout().lock();
    let result = match &args.command {
        Some(SkillsCommand::Show { name }) => {
            let Some(file) = due_skills::find(name) else {
                return unknown_skill(args.output, name);
            };
            match args.output {
                Output::Text => stdout.write_all(file.content().as_bytes()),
                Output::Json => {
                    let mut skill = metadata(file);
                    // Keep the name in legacy show responses, including the singular session alias.
                    if name == "session" {
                        skill["name"] = json!(name);
                    }
                    skill["content"] = json!(file.content());
                    write_json(
                        &mut stdout,
                        &json!({"schema_version": 1, "cli_version": env!("CARGO_PKG_VERSION"), "skill": skill}),
                    )
                }
            }
        }
        list => {
            let all = matches!(list, Some(SkillsCommand::List { all: true }));
            let mut files = due_skills::files().filter(|f| all || f.file == "SKILL.md");
            match args.output {
                Output::Text => files.try_for_each(|f| {
                    let name = if f.kind == "reference" {
                        f.path()
                    } else {
                        f.name()
                    };
                    writeln!(stdout, "{}\t{}\t{}", name, f.kind, f.description())
                }),
                Output::Json => write_json(
                    &mut stdout,
                    &json!({
                        "schema_version": 1, "cli_version": env!("CARGO_PKG_VERSION"),
                        "skills": files.map(metadata).collect::<Vec<_>>()
                    }),
                ),
            }
        }
    };
    output_status(result.and_then(|_| stdout.flush()))
}

fn unknown_skill(output: Output, name: &str) -> ExitCode {
    let message =
        format!("unknown skill {name:?}; use `due skills list` to discover available names");
    let outcome = match output {
        Output::Json => {
            let mut stdout = io::stdout().lock();
            write_json(
                &mut stdout,
                &json!({
                    "schema_version": 1,
                    "cli_version": env!("CARGO_PKG_VERSION"),
                    "error": {"kind": "invalid_input", "message": message}
                }),
            )
            .and_then(|_| stdout.flush())
        }
        Output::Text => writeln!(io::stderr().lock(), "due: {message}"),
    };
    if outcome.is_err() {
        return output_status(outcome);
    }
    ExitCode::from(2)
}

fn write_json(writer: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writeln!(writer)
}

fn output_status(outcome: io::Result<()>) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if error.kind() != io::ErrorKind::BrokenPipe {
                let _ = writeln!(
                    io::stderr().lock(),
                    "due: failed to write skill output: {error}"
                );
            }
            ExitCode::from(1)
        }
    }
}
