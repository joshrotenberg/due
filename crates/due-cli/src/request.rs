//! A request/profile supplies defaults for one invocation; explicit CLI values win.

use std::{io, path::PathBuf};

use clap::ValueEnum;
use due_core::{oneshot::validate_env_names, types::MAX_INPUT};
use serde::{Deserialize, Deserializer, de};

use crate::{
    cli::{PromptSource, Provider, ResumeCheckMode, RunArgs, RunCommand, parse_timeout},
    result::RunError,
};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    schema_version: u32,
    // Missing is allowed for a partial profile, but explicit null is a bad type.
    // Keep strings until after overlay so replaced semantic values are not used.
    #[serde(default, deserialize_with = "present_string")]
    pub(crate) provider: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    pub(crate) prompt: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    pub(crate) instructions: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    pub(crate) access: Option<String>,
    #[serde(default)]
    pub(crate) net: bool,
    #[serde(default, deserialize_with = "present_string")]
    pub(crate) env_mode: Option<String>,
    #[serde(default, deserialize_with = "env_names")]
    pub(crate) env: Vec<String>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) timeout: Option<String>,
    pub(crate) schema: Option<PathBuf>,
    pub(crate) resume: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    pub(crate) resume_check: Option<String>,
    #[serde(default)]
    pub(crate) ephemeral: bool,
    #[serde(default)]
    pub(crate) native_args: Vec<String>,
}

fn present_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

fn env_names<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let names = Vec::deserialize(deserializer)
        .map_err(|_| de::Error::custom("env must be an array of variable names"))?;
    validate_env_names(&names)
        .map_err(|error| de::Error::custom(format!("field env: {}", error.message)))?;
    Ok(names)
}

fn read_request(input: &RunCommand) -> Result<Request, RunError> {
    if let Some(name) = &input.profile {
        let (path, source) = crate::profiles::read(name)?;
        return decode_from(&source, &format!("profile file {}", path.display()));
    }
    let Some(path) = &input.request else {
        return Ok(Request::default());
    };
    if path.as_os_str() == "-" && input.stdin {
        return Err(RunError::invalid(
            "--request - and --stdin cannot both read stdin; use a request file or --prompt",
        ));
    }
    // Struct deserialization rejects duplicates, unknown keys, wrong JSON types,
    // and trailing documents before overlay. Paths retain caller cwd semantics.
    let source = if path.as_os_str() == "-" {
        io::read_to_string(io::stdin())
    } else {
        std::fs::read_to_string(path)
    }
    .map_err(|error| RunError::invalid(format!("cannot read --request: {error}")))?;
    decode(&source)
}

/// Parse the existing versioned profile before any caller-specific overlay.
pub(crate) fn decode(source: &str) -> Result<Request, RunError> {
    decode_from(source, "--request")
}

fn decode_from(source: &str, label: &str) -> Result<Request, RunError> {
    let request: Request = serde_json::from_str(source)
        .map_err(|error| RunError::invalid(format!("invalid {label} JSON: {error}")))?;
    if request.schema_version != 1 {
        return Err(RunError::invalid(format!(
            "unsupported request schema_version {}; expected 1",
            request.schema_version
        )));
    }
    Ok(request)
}

pub fn resolve(
    input: RunCommand,
    known_provider: &mut Option<Provider>,
) -> Result<RunArgs, RunError> {
    let request = read_request(&input)?;
    let provider = match input.provider {
        Some(provider) => provider,
        None => request
            .provider
            .as_deref()
            .ok_or_else(|| {
                RunError::invalid(
                    "a provider is required after merging the request and CLI options",
                )
            })?
            .parse()
            .map_err(|error| RunError::invalid(format!("invalid request provider: {error}")))?,
    };
    *known_provider = Some(provider);
    let instructions = if input.no_instructions {
        None
    } else {
        request.instructions
    };
    if let Some(instructions) = &instructions {
        // Leave room for the two-byte separator and a one-byte prompt.
        if instructions.len() > MAX_INPUT - 3 {
            return Err(RunError::invalid(
                "instructions must leave room for a prompt within 1 MiB",
            ));
        }
        if instructions.trim().is_empty() {
            return Err(RunError::invalid("instructions must not be blank"));
        }
    }
    let prompt = if input.editor {
        PromptSource::Editor(request.prompt)
    } else if input.stdin {
        PromptSource::Stdin
    } else {
        let prompt = input.prompt.or(request.prompt).ok_or_else(|| {
            RunError::invalid("a prompt is required after merging the request and CLI options; use --prompt or --stdin")
        })?;
        if prompt.trim().is_empty() {
            return Err(RunError::invalid("prompt must not be empty"));
        }
        PromptSource::Text(prompt)
    };
    let model = input.model.or(request.model);
    let resume = input.resume.or(request.resume);
    for (name, value) in [("model", &model), ("resume", &resume)] {
        if value.as_ref().is_some_and(String::is_empty) {
            return Err(RunError::invalid(format!("{name} must not be empty")));
        }
    }
    let ephemeral = input.ephemeral || (!input.no_ephemeral && request.ephemeral);
    if resume.is_some() && ephemeral {
        return Err(RunError::invalid(
            "resume conflicts with ephemeral after merging the request and CLI options; use --no-ephemeral",
        ));
    }
    let cli_resume_check = if input.no_resume_check {
        Some(("--no-resume-check", ResumeCheckMode::Skip))
    } else {
        input.resume_check.map(|mode| ("--resume-check", mode))
    };
    let resume_check = match cli_resume_check {
        Some((flag, _)) if resume.is_none() => {
            return Err(RunError::invalid(format!(
                "{flag} requires a resume ID after merging the request and CLI options"
            )));
        }
        Some((_, mode)) => Some(mode),
        None => request
            .resume_check
            .as_deref()
            .map(|mode| ResumeCheckMode::from_str(mode, false))
            .transpose()
            .map_err(|error| RunError::invalid(format!("invalid request resume_check: {error}")))?,
    };
    let effort = match input.effort {
        Some(effort) => Some(effort),
        None => request
            .effort
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|error| RunError::invalid(format!("invalid request effort: {error}")))?,
    };
    let access = match input.access {
        Some(access) => Some(access),
        None => request
            .access
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|error| RunError::invalid(format!("invalid request access: {error}")))?,
    };
    let env_mode = match input.env_mode {
        Some(mode) => Some(mode),
        None => request
            .env_mode
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|error| RunError::invalid(format!("invalid request env_mode: {error}")))?,
    };
    if access.is_none() && env_mode.is_some() {
        let source = if input.env_mode.is_some() {
            "--env-mode on the command line"
        } else {
            "request field env_mode"
        };
        return Err(RunError::invalid(format!(
            "{source} requires --access or the request's access field"
        )));
    }
    let timeout = match input.timeout {
        Some(timeout) => Some(timeout),
        None => request
            .timeout
            .as_deref()
            .map(parse_timeout)
            .transpose()
            .map_err(|error| RunError::invalid(format!("invalid request timeout: {error}")))?,
    };
    let native_args = if input.clear_native_args {
        Vec::new()
    } else if input.native_args.is_empty() {
        request.native_args
    } else {
        input.native_args
    };
    Ok(RunArgs {
        profile: input.profile,
        provider,
        prompt,
        instructions,
        model,
        effort,
        access,
        net: input.net || (!input.no_net && request.net),
        env_mode: env_mode.unwrap_or_default(),
        env: if input.no_env {
            Vec::new()
        } else if input.env.is_empty() {
            request.env
        } else {
            input.env
        },
        cwd: input.cwd.or(request.cwd),
        timeout,
        output: input.output,
        schema: input.schema.or(request.schema),
        resume,
        resume_check: resume_check.map(Into::into).unwrap_or_default(),
        ephemeral,
        dry_run: input.dry_run,
        binary: input.binary,
        trace: input.trace,
        trace_file: input.trace_file,
        trace_interval: input.trace_interval,
        trace_detail: input.trace_detail,
        native_args,
    })
}
