use std::{path::PathBuf, time::Duration};

use clap::{
    ArgGroup, ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
};
use due_core::oneshot::{EnvMode, ResumeCheck};

pub const NAME: &str = "due";

#[derive(Debug, Parser)]
#[command(
    name = NAME,
    version,
    about = "Delegate and supervise coding work with Claude Code or Codex",
    after_long_help = crate::help::overview()
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

pub(crate) fn command() -> clap::Command {
    crate::help::configure(Cli::command())
}

pub fn parse() -> Cli {
    let args: Vec<_> = std::env::args_os().collect();
    let error = match try_parse_from(&args) {
        Ok(cli) => return cli,
        Err(error) => error,
    };
    #[cfg(feature = "recall")]
    if error.use_stderr() && redact_usage_error(&args) {
        use std::io::{IsTerminal, Write};

        let rendered = error.render();
        let message = rendered.to_string();
        let redacted = due_recall::redact::redact_str(&message);
        if redacted != message {
            let mut stderr = std::io::stderr().lock();
            let styled = (stderr.is_terminal() && std::env::var_os("NO_COLOR").is_none())
                .then(|| redact_styled_error(&rendered, &redacted))
                .flatten();
            let _ = stderr.write_all(styled.as_deref().unwrap_or(&redacted).as_bytes());
            std::process::exit(error.exit_code());
        }
    }
    error.exit()
}

pub(crate) fn try_parse_from(args: &[std::ffi::OsString]) -> Result<Cli, clap::Error> {
    let mut tree = command();
    let matches = tree.try_get_matches_from_mut(args)?;
    if let Some(error) = help_route(&mut tree, &matches) {
        return Err(error);
    }
    Cli::from_arg_matches(&matches).map_err(|error| error.format(&mut tree))
}

fn help_route(tree: &mut clap::Command, matches: &ArgMatches) -> Option<clap::Error> {
    let (name, submatches) = matches.subcommand()?;
    if name != "help" {
        return help_route(tree.find_subcommand_mut(name).unwrap(), submatches);
    }

    tree.build();
    let mut target = tree;
    if let Some(path) = submatches.get_many::<std::ffi::OsString>("command") {
        for name in path {
            if target.find_subcommand(name).is_none() {
                return Some(target.error(
                    clap::error::ErrorKind::InvalidSubcommand,
                    format!("unrecognized subcommand '{}'", name.to_string_lossy()),
                ));
            }
            target = target.find_subcommand_mut(name).unwrap();
        }
    }
    Some(
        target
            .try_get_matches_from_mut([NAME, "--help"])
            .unwrap_err(),
    )
}

#[cfg(feature = "recall")]
fn redact_usage_error(args: &[std::ffi::OsString]) -> bool {
    match args {
        [_, command, ..] if command == "recall" => !no_redact_before_error(args),
        [_, help, command, ..] => help == "help" && command == "recall",
        _ => false,
    }
}

#[cfg(feature = "recall")]
fn redact_styled_error(rendered: &clap::builder::StyledStr, redacted: &str) -> Option<String> {
    let ansi = rendered.ansi().to_string();
    let styled = clap::builder::StyledStr::from(due_recall::redact::redact(&ansi));
    // A style escape can split a secret. Keep styling only if the visible text
    // matches the redaction of clap's plain rendering.
    (styled.to_string() == redacted).then(|| styled.ansi().to_string())
}

#[cfg(feature = "recall")]
fn no_redact_before_error(args: &[std::ffi::OsString]) -> bool {
    use clap::error::ErrorKind;

    let Some(flag) = args
        .iter()
        .enumerate()
        .skip(2)
        .take_while(|(_, arg)| *arg != "--")
        .find_map(|(i, arg)| (arg == "--no-redact").then_some(i))
    else {
        return false;
    };
    // A prefix ending at the opt-out may be incomplete. A token or value error
    // in that prefix means clap did not reach the opt-out.
    match try_parse_from(&args[..=flag]) {
        Ok(_) => true,
        Err(error) => matches!(
            error.kind(),
            ErrorKind::MissingRequiredArgument | ErrorKind::MissingSubcommand
        ),
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run one assignment, optionally continuing a saved native session.
    Run(Box<RunCommand>),
    /// Read local Claude Code and Codex sessions.
    Session(crate::session::SessionArgs),
    /// Drive a provider TUI in a private tmux server.
    #[cfg(feature = "pilot")]
    Pilot(crate::pilot::PilotArgs),
    /// Search and read past Claude Code and Codex sessions.
    #[cfg(feature = "recall")]
    Recall(crate::recall::RecallArgs),
    /// Host a resident session over JSON-RPC stdio for a custom client.
    #[cfg(feature = "rpc")]
    #[command(after_long_help = crate::help::RPC)]
    Rpc,
    /// Host Due workers for an MCP client over stdio.
    #[cfg(feature = "mcp-stdio")]
    #[command(after_long_help = crate::help::mcp())]
    Mcp(crate::mcp::McpArgs),
    /// Open an interactive mcp-repl session with Due.
    #[cfg(all(unix, feature = "mcp-stdio"))]
    #[command(after_long_help = crate::help::REPL)]
    Repl(crate::repl::ReplArgs),
    /// Install, remove or inspect the bundled plugin in local agent hosts.
    Plugin(crate::plugin::PluginArgs),
    /// Discover and read the guides embedded in this binary.
    Skills(SkillsArgs),
    /// Export a versioned request, result or trace JSON Schema.
    Schema(crate::contracts::SchemaArgs),
    /// Inspect a saved progress trace offline.
    Trace(crate::trace_summary::TraceArgs),
    /// Report the compiled version, revision and features.
    BuildInfo(crate::build_info::BuildInfoArgs),
}

#[derive(Debug, Args)]
#[command(after_long_help = crate::help::SKILLS)]
pub struct SkillsArgs {
    /// Format.
    #[arg(long_help = "Choose Markdown guidance or a versioned JSON document.")]
    #[arg(long, value_enum, default_value = "text", global = true)]
    pub output: Output,

    #[command(subcommand)]
    pub command: Option<SkillsCommand>,
}

#[derive(Debug, Subcommand)]
pub enum SkillsCommand {
    /// List entry skills, kinds and descriptions. This is the default action.
    #[command(after_long_help = crate::help::SKILLS_LIST)]
    List {
        /// Include reference files.
        #[arg(long)]
        all: bool,
    },
    /// Print an embedded entry skill or reference file.
    #[command(after_long_help = crate::help::SKILLS_SHOW)]
    Show {
        /// Installed guide name.
        #[arg(
            long_help = "Select an entry, a legacy guide name, or a path from due skills list --all."
        )]
        #[arg(value_name = "NAME")]
        name: String,
    },
}

pub use due::types::{Access, Effort, Provider, parse_timeout};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum Output {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TraceFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum ResumeCheckMode {
    Enforce,
    Require,
    Skip,
}

impl From<ResumeCheckMode> for ResumeCheck {
    fn from(mode: ResumeCheckMode) -> Self {
        match mode {
            ResumeCheckMode::Enforce => Self::Enforce,
            ResumeCheckMode::Require => Self::Require,
            ResumeCheckMode::Skip => Self::Skip,
        }
    }
}

#[derive(Debug, Args)]
#[command(
    group(ArgGroup::new("prompt_source").args(["prompt", "stdin", "editor"])),
    group(ArgGroup::new("progress_sink").multiple(true).args(["trace", "trace_file"])),
    after_long_help = crate::help::RUN
)]
pub struct RunCommand {
    /// JSON task or profile.
    #[arg(
        long_help = "Read a version-1 task or partial profile from a file, or use --request - \
        to read it from stdin. Explicit execution flags override file values. \
        Omitted flags inherit. Paths resolve from the caller directory."
    )]
    #[arg(long, value_name = "FILE|-", help_heading = "Request and prompt")]
    pub request: Option<PathBuf>,

    /// Load a named request profile.
    #[arg(
        long_help = "Load NAME.json from the profile directory. The file uses the same \
        schema and overrides as --request. Names use 1 to 64 ASCII letters, digits, \
        underscores or hyphens. Use --profile=NAME for names that start with a hyphen."
    )]
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with = "request",
        help_heading = "Request and prompt"
    )]
    pub profile: Option<String>,

    /// List named request profiles.
    #[arg(
        long_help = "List the profile directory and available names without starting a \
        provider. Combine this only with --output. JSON output has dir and profiles fields."
    )]
    #[arg(
        long,
        conflicts_with_all = [
            "request", "profile", "provider", "prompt", "stdin", "editor", "no_instructions",
            "model", "effort",
            "access", "net", "no_net", "env_mode", "env", "no_env", "cwd", "timeout",
            "result_file", "correlation_id", "schema", "resume", "resume_check",
            "no_resume_check", "ephemeral", "no_ephemeral", "dry_run", "binary", "trace",
            "trace_file", "trace_interval", "trace_detail", "clear_native_args", "native_args",
        ],
        help_heading = "Request and prompt"
    )]
    pub list_profiles: bool,

    /// Provider CLI.
    #[arg(
        long_help = "Select Claude Code or Codex. The selected CLI uses its existing \
        authentication and settings unless an access policy changes them."
    )]
    #[arg(
        long,
        value_parser = provider_parser(),
        required_unless_present_any = ["request", "profile", "list_profiles"],
        help_heading = "Request and prompt"
    )]
    pub provider: Option<Provider>,

    /// Assignment text.
    #[arg(
        long_help = "Send the prompt to the provider through stdin. This replaces any prompt \
        from the request profile."
    )]
    #[arg(short = 'p', long, value_name = "TEXT", allow_hyphen_values = true, required_unless_present_any = ["request", "profile", "list_profiles", "stdin", "editor"], help_heading = "Request and prompt")]
    pub prompt: Option<String>,

    /// Read the prompt from stdin.
    #[arg(
        long_help = "Read the complete prompt from stdin and replace any prompt from the \
        request profile. Use a file for --request when passing --stdin."
    )]
    #[arg(long, help_heading = "Request and prompt")]
    pub stdin: bool,

    /// Edit the prompt on a terminal.
    #[arg(
        long_help = "Edit the prompt on the controlling terminal. The request prompt supplies \
        initial text. Due adds request instructions after editing. For example, use \
        `due run --provider codex --editor --output json`."
    )]
    #[arg(long, help_heading = "Request and prompt")]
    pub editor: bool,

    /// Skip request instructions for this run.
    #[arg(long_help = "Skip the standing instructions from the request or profile for this run.")]
    #[arg(long, help_heading = "Request and prompt")]
    pub no_instructions: bool,

    /// Native model name or alias.
    #[arg(
        long_help = "Select the native model by name or alias. Omit this to inherit the profile \
        model or use the provider default."
    )]
    #[arg(long, value_name = "ID", value_parser = clap::builder::NonEmptyStringValueParser::new(), help_heading = "Execution")]
    pub model: Option<String>,

    /// Effort.
    #[arg(
        long_help = "Set the reasoning effort. Available levels depend on the provider and model."
    )]
    #[arg(long, value_parser = effort_parser(), help_heading = "Execution")]
    pub effort: Option<Effort>,

    /// Sandbox policy.
    #[arg(
        long_help = "Choose the provider sandbox policy. Use read to permit file reads and \
        commands. Use edit to also allow changes in the working directory. See ACCESS below \
        for native limits."
    )]
    #[arg(long, value_parser = access_parser(), help_heading = "Execution")]
    pub access: Option<Access>,

    /// Allow networking under an access mode.
    #[arg(
        long_help = "Allow command networking and local sockets under an access mode. \
        Provider limits apply. See ACCESS below."
    )]
    #[arg(long, help_heading = "Execution")]
    pub net: bool,

    /// Turn off networking granted by the profile.
    #[arg(long_help = "Turn off networking granted by the profile for this run.")]
    #[arg(long, conflicts_with = "net", help_heading = "Execution")]
    pub no_net: bool,

    /// Environment.
    #[arg(
        long_help = "Choose the worker environment policy. Filter is the default and removes \
        secret-looking names and values. Allowlist keeps a fixed baseline and selected \
        provider variables. This option overrides request env_mode and requires an access mode."
    )]
    #[arg(long, value_name = "MODE", value_parser = env_mode_parser(), help_heading = "Execution")]
    pub env_mode: Option<EnvMode>,

    /// Pass an environment variable.
    #[arg(
        long_help = "Pass a caller variable through the environment policy. An access policy is \
        required. Repeat --env NAME to pass more variables."
    )]
    #[arg(long, value_name = "NAME", help_heading = "Execution")]
    pub env: Vec<String>,

    /// Clear the profile's environment pass-through list.
    #[arg(long_help = "Clear the profile's environment pass-through list for this run.")]
    #[arg(long, conflicts_with = "env", help_heading = "Execution")]
    pub no_env: bool,

    /// Provider working directory.
    #[arg(
        long_help = "Set the provider's working directory. It defaults to the caller directory. \
        The prompt editor still opens in Due's working directory."
    )]
    #[arg(short = 'C', long, value_name = "DIR", help_heading = "Execution")]
    pub cwd: Option<PathBuf>,

    /// Provider deadline.
    #[arg(
        long_help = "Set the provider execution deadline. Give a duration such as 30s or 5m. \
        If omitted, there is no deadline."
    )]
    #[arg(long, value_name = "DURATION", value_parser = parse_timeout, help_heading = "Execution")]
    pub timeout: Option<Duration>,

    /// Format.
    #[arg(
        long_help = "Choose final answer text or one Due JSON result, including runtime errors. \
        Use --schema to request JSON from the model. Inspect status and error in \
        the result, then independently verify task effects."
    )]
    #[arg(long, value_enum, default_value = "text", help_heading = "Output")]
    pub output: Output,

    /// Save the JSON result to a new file.
    #[arg(
        long_help = "Reserve a new file before resolving the request and replace it with \
        the final JSON result. Works with either stdout format."
    )]
    #[arg(long, value_name = "PATH", help_heading = "Output")]
    pub result_file: Option<PathBuf>,

    /// Label the result and trace start.
    #[arg(
        long_help = "Label the result and trace start with caller-supplied text. Use \
        1 to 256 UTF-8 bytes without control characters."
    )]
    #[arg(long, value_name = "TEXT", help_heading = "Progress")]
    pub correlation_id: Option<String>,

    /// Answer JSON Schema file.
    #[arg(
        long_help = "Request a structured answer with a provider-supported JSON Schema. \
        Due reports the result without independently validating that answer."
    )]
    #[arg(long, value_name = "FILE", help_heading = "Output")]
    pub schema: Option<PathBuf>,

    /// Continue a native session.
    #[arg(
        long_help = "Continue a saved native session or thread. Pass the ID returned as \
        result.session_id. For example, use `due run --provider claude --resume 019ac2f4 -p Continue`."
    )]
    #[arg(long, value_name = "ID", conflicts_with = "ephemeral", value_parser = clap::builder::NonEmptyStringValueParser::new(), help_heading = "Execution")]
    pub resume: Option<String>,

    /// Policy.
    #[arg(
        long_help = "Choose how to check a session before resuming it. The default, enforce, \
        refuses sessions in use. Require proceeds only when the check reports clear. \
        Skip bypasses the check. This option overrides the profile and requires a resume ID."
    )]
    #[arg(long, value_enum, value_name = "MODE", help_heading = "Execution")]
    pub(crate) resume_check: Option<ResumeCheckMode>,

    /// Skip the resume holder check.
    #[arg(
        long_help = "Skip the resume check. This is shorthand for --resume-check skip and \
        conflicts with --resume-check. It overrides the profile and requires a resume ID."
    )]
    #[arg(long, conflicts_with = "resume_check", help_heading = "Execution")]
    pub no_resume_check: bool,

    /// Request an ephemeral session.
    #[arg(long_help = "Ask the provider to avoid persisting this session. It cannot be resumed.")]
    #[arg(long, conflicts_with = "no_ephemeral", help_heading = "Execution")]
    pub ephemeral: bool,

    /// Allow session persistence.
    #[arg(
        long_help = "Allow session persistence, overriding a profile with ephemeral set to true."
    )]
    #[arg(long, help_heading = "Execution")]
    pub no_ephemeral: bool,

    /// Preview the provider invocation.
    #[arg(
        long_help = "Validate and show the merged invocation without starting the provider. \
        Using --editor still opens the editor."
    )]
    #[arg(long, help_heading = "Planning")]
    pub dry_run: bool,

    /// Provider executable override.
    #[arg(long_help = "Override the provider executable that Due normally looks up on PATH.")]
    #[arg(long, value_name = "PATH", help_heading = "Execution")]
    pub binary: Option<PathBuf>,

    /// Progress format.
    #[arg(
        long_help = "Print live progress to stderr. Bare --trace selects text. Use --trace=json \
        for JSON Lines."
    )]
    #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "text", require_equals = true, help_heading = "Progress")]
    pub trace: Option<TraceFormat>,

    /// Write a new JSONL progress log.
    #[arg(
        long_help = "Write a new JSONL progress log. The file must not already exist. Use \
        --trace-file without --trace to save progress without printing it."
    )]
    #[arg(long, value_name = "PATH", help_heading = "Progress")]
    pub trace_file: Option<PathBuf>,

    /// Waiting heartbeat interval.
    #[arg(long_help = "Emit waiting heartbeats while tracing. The default interval is 5s.")]
    #[arg(long, value_name = "DURATION", value_parser = parse_timeout, help_heading = "Progress")]
    pub trace_interval: Option<Duration>,

    /// Include provider activity detail.
    #[arg(
        long_help = "Include supported activity labels and messages, which may contain content. \
        This requires a progress sink."
    )]
    #[arg(long, requires = "progress_sink", help_heading = "Progress")]
    pub trace_detail: bool,

    /// Clear inherited native arguments.
    #[arg(long_help = "Discard all native_args from the request profile.")]
    #[arg(long, conflicts_with = "native_args", help_heading = "Native options")]
    pub clear_native_args: bool,

    /// Arguments for the provider.
    #[arg(
        long_help = "Put arguments after -- to replace the entire profile native_args list. \
        Due forwards them in order without a shell. A bare -- inherits the list."
    )]
    #[arg(
        last = true,
        value_name = "NATIVE_ARGS",
        allow_hyphen_values = true,
        help_heading = "Native options"
    )]
    pub native_args: Vec<String>,
}

#[derive(Debug)]
pub enum PromptSource {
    Text(String),
    Stdin,
    Editor(Option<String>),
}

/// Fully resolved execution options.
#[derive(Debug)]
pub struct RunArgs {
    pub profile: Option<String>,
    pub provider: Provider,
    pub prompt: PromptSource,
    pub instructions: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub access: Option<Access>,
    pub net: bool,
    pub env_mode: EnvMode,
    pub env: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Option<Duration>,
    pub output: Output,
    pub schema: Option<PathBuf>,
    pub resume: Option<String>,
    pub resume_check: ResumeCheck,
    pub ephemeral: bool,
    pub dry_run: bool,
    pub binary: Option<PathBuf>,
    pub trace: Option<TraceFormat>,
    pub trace_file: Option<PathBuf>,
    pub trace_interval: Option<Duration>,
    pub trace_detail: bool,
    pub native_args: Vec<String>,
}

impl RunArgs {
    pub fn execution_options(&self) -> due_core::oneshot::RunOptions {
        let mut options = due_core::oneshot::RunOptions::new(self.provider);
        options.model = self.model.clone();
        options.effort = self.effort;
        options.access = self.access;
        options.net = self.net;
        options.env_mode = self.env_mode;
        options.env = self.env.clone();
        options.cwd = self.cwd.clone();
        options.timeout = self.timeout;
        options.schema = self.schema.clone();
        options.resume = self.resume.clone();
        options.resume_check = self.resume_check;
        options.ephemeral = self.ephemeral;
        options.dry_run = self.dry_run;
        options.binary = self.binary.clone();
        options.native_args = self.native_args.clone();
        options
    }
}

fn provider_parser() -> impl clap::builder::TypedValueParser<Value = Provider> {
    use clap::builder::TypedValueParser;
    clap::builder::PossibleValuesParser::new(["claude", "codex"])
        .map(|value| value.parse().expect("validated provider"))
}
fn access_parser() -> impl clap::builder::TypedValueParser<Value = Access> {
    use clap::builder::TypedValueParser;
    clap::builder::PossibleValuesParser::new(["read", "edit"])
        .map(|value| value.parse().expect("validated access"))
}

fn env_mode_parser() -> impl clap::builder::TypedValueParser<Value = EnvMode> {
    use clap::builder::TypedValueParser;
    clap::builder::PossibleValuesParser::new(["filter", "allowlist"])
        .map(|value| value.parse().expect("validated environment mode"))
}

fn effort_parser() -> impl clap::builder::TypedValueParser<Value = Effort> {
    use clap::builder::TypedValueParser;
    clap::builder::PossibleValuesParser::new(["low", "medium", "high"])
        .map(|value| value.parse().expect("validated effort"))
}
