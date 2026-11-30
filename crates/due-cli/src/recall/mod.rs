mod hook;

use std::process::ExitCode;

use clap::{Args, Subcommand};
use due_recall::Provider;
use due_recall::index::{Order, SearchOpts};
use due_recall::sessions::{self, Ctx, ListOpts};
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Args)]
#[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
pub struct RecallArgs {
    /// Show secrets in output instead of [redacted:<kind>].
    #[arg(long, global = true)]
    no_redact: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Full-text search across every session. Brings the index up to date first, within
    /// DUE_RECALL_INDEX_BUDGET_MS.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Search(SearchArgs),
    /// Find where something was said. Defaults to 5 sessions and 3 matches per session.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Find(SearchArgs),
    /// Sessions newest first.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    List {
        #[arg(long)]
        provider: Option<Provider>,
        /// Only sessions whose project path contains this text (ASCII case-insensitive).
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        /// Matching sessions to skip, from `next_offset` of the previous page.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// true: only Codex sessions from the archived root. false: only sessions not from it.
        #[arg(long)]
        archived: Option<bool>,
        /// Only sessions with this origin (cli, claude-desktop, sdk-cli, exec, vscode).
        #[arg(long)]
        origin: Option<String>,
        /// Include sessions started by another session; =false hides them. Default:
        /// DUE_RECALL_INCLUDE_SUBAGENTS, hidden unless set.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        include_subagents: Option<bool>,
        /// Include claude -p and codex exec sessions; =false hides them. Default:
        /// DUE_RECALL_INCLUDE_AUTOMATED, hidden unless set.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        include_automated: Option<bool>,
        /// Only sessions last written at or after this: 2026-10-01, an RFC 3339 time (Z or numeric offset), or 2d.
        #[arg(long)]
        since: Option<String>,
        /// Only sessions last written before this, in the same forms.
        #[arg(long)]
        until: Option<String>,
    },
    /// One session's metadata, resumability, and resume command.
    ///
    /// The resumable field reflects transcript size only. Use due session show ID
    /// to see who holds the session. Due run --resume ID refuses a held session.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Show {
        /// Session id or unambiguous prefix.
        id: String,
        #[arg(long)]
        provider: Option<Provider>,
    },
    /// One page of a session's projected transcript.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Transcript {
        id: String,
        #[arg(long)]
        provider: Option<Provider>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        limit: Option<usize>,
        /// The `revision` the previous page reported. A session that has only grown is read as
        /// it was at that revision; anything else fails.
        #[arg(long)]
        expected_revision: Option<String>,
    },
    /// The whole session as plain text, in parts of DUE_RECALL_RESPONSE_MAX_CHARS, for
    /// reading or summarizing.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Text {
        id: String,
        #[arg(long)]
        provider: Option<Provider>,
        /// The character to start from, for the next part (truncated.next_offset).
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// The `revision` the previous part reported. A session that has only grown is read as
        /// it was at that revision; anything else fails.
        #[arg(long)]
        expected_revision: Option<String>,
    },
    /// Bring the search index fully up to date, with no time budget.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Index {
        /// Discard the index and build it again.
        #[arg(long)]
        rebuild: bool,
    },
    /// Report paths, limits, the index, and what the archives contain.
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::RECALL)]
    Doctor,
    /// Handle provider hook payloads.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        event: HookCommand,
    },
}

#[derive(Debug, Args)]
struct SearchArgs {
    /// Words and "quoted phrases", all required.
    query: String,
    /// Treat the query as an FTS5 expression.
    #[arg(long, conflicts_with = "regex")]
    fts: bool,
    /// Treat the query as a case-insensitive regular expression.
    #[arg(long)]
    regex: bool,
    #[arg(long)]
    provider: Option<Provider>,
    /// Only sessions whose project path contains this text (ASCII case-insensitive).
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    origin: Option<String>,
    /// Include sessions started by another session; =false hides them. Default:
    /// DUE_RECALL_INCLUDE_SUBAGENTS, hidden unless set.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    include_subagents: Option<bool>,
    /// Include sessions written in the last few minutes (DUE_RECALL_ACTIVE_WINDOW_S);
    /// =false hides them. Default: DUE_RECALL_INCLUDE_ACTIVE, hidden unless set.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    include_active: Option<bool>,
    /// Include claude -p and codex exec sessions; =false hides them. Default:
    /// DUE_RECALL_INCLUDE_AUTOMATED, hidden unless set.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    include_automated: Option<bool>,
    /// Leave out this session id.
    #[arg(long)]
    exclude_session: Option<String>,
    /// Only sessions last written at or after this: 2026-10-01, an RFC 3339 time (Z or numeric offset), or 2d.
    #[arg(long)]
    since: Option<String>,
    /// Only sessions last written before this, in the same forms.
    #[arg(long)]
    until: Option<String>,
    #[arg(long)]
    limit: Option<usize>,
    /// Matching sessions to skip, from `next_offset` of the previous page.
    #[arg(long, default_value_t = 0)]
    offset: usize,
    /// true: only Codex sessions from the archived root. false: only sessions not from it.
    #[arg(long)]
    archived: Option<bool>,
    /// Matching records shown per session.
    #[arg(long)]
    per_session: Option<usize>,
    /// Order sessions by most recent instead of best match.
    #[arg(long)]
    recent: bool,
}

impl From<SearchArgs> for SearchOpts {
    fn from(args: SearchArgs) -> Self {
        Self {
            query: args.query,
            fts: args.fts,
            regex: args.regex,
            provider: args.provider,
            project: args.project,
            origin: args.origin,
            include_subagents: args.include_subagents,
            include_active: args.include_active,
            include_automated: args.include_automated,
            exclude_session: args.exclude_session,
            since: args.since,
            until: args.until,
            limit: args.limit,
            offset: args.offset,
            archived: args.archived,
            per_session: args.per_session,
            order: if args.recent {
                Order::Recent
            } else {
                Order::Relevance
            },
        }
    }
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Print context naming the current session from a SessionStart payload on stdin.
    SessionStart {
        /// The host. Inferred from the transcript path when omitted.
        #[arg(long)]
        provider: Option<Provider>,
    },
}

struct Output {
    redact: bool,
}

impl Output {
    fn print(&self, value: &impl Serialize) -> ExitCode {
        let mut v = match serde_json::to_value(value) {
            Ok(v) => v,
            Err(e) => return self.fail(e),
        };
        if self.redact {
            due_recall::redact::redact_value(&mut v);
        }
        match serde_json::to_string_pretty(&v) {
            Ok(s) => {
                println!("{s}");
                ExitCode::SUCCESS
            }
            Err(e) => self.fail(e),
        }
    }

    fn fail(&self, e: impl std::fmt::Display) -> ExitCode {
        self.error(e);
        ExitCode::FAILURE
    }

    fn session_failure(&self, error: sessions::Error) -> ExitCode {
        if matches!(
            error,
            sessions::Error::Index(due_recall::index::IndexError::HomeConflict(_))
        ) {
            self.error(error);
            ExitCode::from(2)
        } else {
            self.fail(error)
        }
    }

    fn error(&self, e: impl std::fmt::Display) {
        let msg = e.to_string();
        let msg = if self.redact {
            due_recall::redact::redact_str(&msg).into_owned()
        } else {
            msg
        };
        eprintln!("due recall: {msg}");
    }
}

/// Progress lines as a person reads them: the message alone, no time, level, or target.
struct Plain;

impl<S, N> tracing_subscriber::fmt::FormatEvent<S, N> for Plain
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        mut w: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        write!(w, "due recall: ")?;
        ctx.field_format().format_fields(w.by_ref(), event)?;
        writeln!(w)
    }
}

/// Whether progress lines are printed: DUE_RECALL_PROGRESS when it is a recognized boolean,
/// otherwise when stderr is a terminal.
fn progress_on() -> bool {
    match due_recall::env_var("PROGRESS")
        .and_then(|value| value.into_string().ok())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => std::io::IsTerminal::is_terminal(&std::io::stderr()),
    }
}

/// Index workers emit diagnostics on their own threads, so Recall needs a global subscriber.
pub(crate) fn init_tracing(recall_only: bool) {
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::{FilterExt, filter_fn};
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let progress = progress_on();
    let env = due_recall::env_var("LOG")
        .and_then(|value| tracing_subscriber::EnvFilter::try_new(value.to_str()?).ok())
        .unwrap_or_else(|| "warn".into());
    let diagnostics = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_filter(env.and(filter_fn(move |m| {
            let target = m.target();
            let recall_target =
                target.starts_with("due_recall::") || target.starts_with("trovador::");
            (!recall_only || recall_target) && !(progress && target == due_recall::PROGRESS)
        })));
    let plain = progress.then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .event_format(Plain)
            .with_filter(filter_fn(|m| {
                m.target() == due_recall::PROGRESS && *m.level() <= tracing::Level::INFO
            }))
    });
    tracing_subscriber::registry()
        .with(diagnostics)
        .with(plain)
        .init();
}

pub fn execute(args: RecallArgs) -> ExitCode {
    if let Command::Hook {
        event: HookCommand::SessionStart { provider },
    } = args.command
    {
        return hook::execute(provider);
    }
    init_tracing(false);
    run(args)
}

fn run(args: RecallArgs) -> ExitCode {
    let output = Output {
        redact: !args.no_redact,
    };
    let mut ctx = Ctx::from_env();
    ctx.limits.redact = output.redact;
    match args.command {
        Command::Hook { .. } => unreachable!("hooks run before Recall initialization"),
        Command::List {
            provider,
            project,
            limit,
            offset,
            archived,
            origin,
            include_subagents,
            include_automated,
            since,
            until,
        } => match sessions::list(
            &ctx,
            &ListOpts {
                provider,
                project,
                limit,
                offset,
                archived,
                origin,
                include_subagents,
                include_automated,
                since,
                until,
            },
        ) {
            Ok(r) => output.print(&r),
            Err(e) => output.session_failure(e),
        },
        Command::Show { id, provider } => match sessions::show(&ctx, &id, provider) {
            Ok(d) => output.print(&d),
            Err(e) => output.session_failure(e),
        },
        Command::Transcript {
            id,
            provider,
            offset,
            limit,
            expected_revision,
        } => match sessions::transcript_at(
            &ctx,
            &id,
            provider,
            offset,
            limit,
            expected_revision.as_deref(),
        ) {
            Ok(t) => output.print(&t),
            Err(e) => output.session_failure(e),
        },
        Command::Text {
            id,
            provider,
            offset,
            expected_revision,
        } => match sessions::text_at(&ctx, &id, provider, offset, expected_revision.as_deref()) {
            Ok(t) => output.print(&t),
            Err(e) => output.session_failure(e),
        },
        Command::Search(search) => match sessions::search(&ctx, &search.into()) {
            Ok(r) => output.print(&r),
            Err(e) => output.session_failure(e),
        },
        Command::Find(search) => match sessions::find(&ctx, &search.into()) {
            Ok(r) => output.print(&r),
            Err(e) => output.session_failure(e),
        },
        Command::Index { rebuild } => match sessions::reindex(&ctx, rebuild) {
            Ok(r) => match sessions::index_status(&ctx) {
                Ok(index) => output.print(&json!({ "refresh": r, "index": index })),
                Err(e) => output.session_failure(e),
            },
            Err(e) => output.session_failure(e),
        },
        Command::Doctor => match due_recall::doctor::report(&ctx) {
            Ok(report) => {
                let code = output.print(&report);
                if report.ok { code } else { ExitCode::FAILURE }
            }
            Err(e) => output.session_failure(e),
        },
    }
}
