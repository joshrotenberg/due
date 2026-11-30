mod hook;

use std::process::ExitCode;

use clap::{Args, Subcommand};
use due_recall::Provider;
use due_recall::index::{Order, SearchOpts};
use due_recall::sessions::{self, Ctx, ListOpts};
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Args)]
#[command(after_long_help = crate::help::recall(crate::help::RECALL))]
pub struct RecallArgs {
    /// Show unredacted content.
    #[arg(long_help = "Show secrets instead of the usual [redacted:<kind>] markers.")]
    #[arg(long, global = true)]
    no_redact: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Search across every session with full text, FTS5, or a regex.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_SEARCH))]
    Search {
        /// Words and phrases to find.
        #[arg(
            long_help = "Search for all words and quoted phrases. Use --fts or --regex to \
            switch syntax."
        )]
        query: String,

        /// Use FTS5 query syntax.
        #[arg(long_help = "Interpret the input as an FTS5 expression. For example, \
            `due recall search --fts 'error AND retry'` requires both terms.")]
        #[arg(long, conflicts_with = "regex")]
        fts: bool,

        /// Use a regular expression.
        #[arg(long_help = "Interpret the query as a case-insensitive regular expression.")]
        #[arg(long)]
        regex: bool,

        /// Filter by provider.
        #[arg(long_help = "Restrict results to Claude Code or Codex.")]
        #[arg(long)]
        provider: Option<Provider>,

        /// Filter by project path.
        #[arg(long_help = "Find project paths containing this text, ignoring ASCII case.")]
        #[arg(long)]
        project: Option<String>,

        /// Filter by session origin.
        #[arg(
            long_help = "Filter sessions by origin. Select cli, claude-desktop, sdk-cli, exec or vscode."
        )]
        #[arg(long)]
        origin: Option<String>,

        /// Include subagent sessions.
        #[arg(
            long_help = "Include sessions started by another session. Set =false to hide them. \
            Omitted uses DUE_RECALL_INCLUDE_SUBAGENTS, hidden by default."
        )]
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true", hide_possible_values = true)]
        include_subagents: Option<bool>,

        /// Include active sessions.
        #[arg(
            long_help = "Include sessions written within DUE_RECALL_ACTIVE_WINDOW_S. Set =false \
            to hide them. Omitted uses DUE_RECALL_INCLUDE_ACTIVE, hidden by default."
        )]
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true", hide_possible_values = true)]
        include_active: Option<bool>,

        /// Include automated sessions.
        #[arg(
            long_help = "Include claude -p and codex exec sessions. Set =false to hide them. \
            Omitted uses DUE_RECALL_INCLUDE_AUTOMATED, hidden by default."
        )]
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true", hide_possible_values = true)]
        include_automated: Option<bool>,

        /// Exclude a session ID.
        #[arg(long_help = "Leave out this session ID, for example the current conversation.")]
        #[arg(long, value_name = "ID")]
        exclude_session: Option<String>,

        /// Earliest last-activity time.
        #[arg(
            long_help = "Include sessions last written at or after an RFC 3339 time (Z or numeric \
            offset), a UTC date such as 2026-10-01, or a duration such as 2d."
        )]
        #[arg(long)]
        since: Option<String>,

        /// Latest last-activity time.
        #[arg(
            long_help = "Include sessions last written before this time. Accepts the same forms \
            as --since."
        )]
        #[arg(long)]
        until: Option<String>,

        /// Maximum results.
        #[arg(long_help = "Limit the number of sessions on this page.")]
        #[arg(long)]
        limit: Option<usize>,

        /// Results to skip.
        #[arg(long_help = "Skip this many matching sessions. Use next_offset to continue.")]
        #[arg(long, default_value_t = 0)]
        offset: usize,

        /// Filter by archived status.
        #[arg(
            long_help = "Filter by whether a session is in the Codex archived root. Set true to \
            show only archived sessions. Set false to exclude them."
        )]
        #[arg(long, hide_possible_values = true)]
        archived: Option<bool>,

        /// Matches per session.
        #[arg(long_help = "Limit the number of matching records shown per session.")]
        #[arg(long)]
        per_session: Option<usize>,

        /// Sort by last activity.
        #[arg(long_help = "Order matches newest first instead of by relevance.")]
        #[arg(long)]
        recent: bool,
    },
    /// Sessions newest first.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_LIST))]
    List {
        /// Filter by provider.
        #[arg(long_help = "Restrict results to Claude Code or Codex.")]
        #[arg(long)]
        provider: Option<Provider>,

        /// Filter by project path.
        #[arg(long_help = "Find project paths containing this text, ignoring ASCII case.")]
        #[arg(long)]
        project: Option<String>,

        /// Maximum results.
        #[arg(long_help = "Limit the number of sessions on this page.")]
        #[arg(long)]
        limit: Option<usize>,

        /// Results to skip.
        #[arg(long_help = "Skip this many matching sessions. Use next_offset to continue.")]
        #[arg(long, default_value_t = 0)]
        offset: usize,

        /// Filter by archived status.
        #[arg(
            long_help = "Filter by whether a session is in the Codex archived root. Set true to \
            show only archived sessions. Set false to exclude them."
        )]
        #[arg(long, hide_possible_values = true)]
        archived: Option<bool>,

        /// Filter by session origin.
        #[arg(
            long_help = "Filter sessions by origin. Select cli, claude-desktop, sdk-cli, exec or vscode."
        )]
        #[arg(long)]
        origin: Option<String>,

        /// Include subagent sessions.
        #[arg(
            long_help = "Include sessions started by another session. Set =false to hide them. \
            Omitted uses DUE_RECALL_INCLUDE_SUBAGENTS, hidden by default."
        )]
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true", hide_possible_values = true)]
        include_subagents: Option<bool>,

        /// Include automated sessions.
        #[arg(
            long_help = "Include claude -p and codex exec sessions. Set =false to hide them. \
            Omitted uses DUE_RECALL_INCLUDE_AUTOMATED, hidden by default."
        )]
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true", hide_possible_values = true)]
        include_automated: Option<bool>,

        /// Earliest last-activity time.
        #[arg(
            long_help = "Include sessions last written at or after an RFC 3339 time (Z or numeric \
            offset), a UTC date such as 2026-10-01, or a duration such as 2d."
        )]
        #[arg(long)]
        since: Option<String>,

        /// Latest last-activity time.
        #[arg(
            long_help = "Include sessions last written before this time. Accepts the same forms \
            as --since."
        )]
        #[arg(long)]
        until: Option<String>,
    },
    /// One session's metadata, resumability, and resume command.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_SHOW))]
    Show {
        /// Session ID or unique prefix.
        #[arg(long_help = "Use a full session ID or an unambiguous prefix.")]
        id: String,

        /// Filter by provider.
        #[arg(long_help = "Restrict results to Claude Code or Codex.")]
        #[arg(long)]
        provider: Option<Provider>,
    },
    /// One page of a session's projected transcript.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_TRANSCRIPT))]
    Transcript {
        /// Session ID or unique prefix.
        #[arg(long_help = "Use a full session ID or an unambiguous prefix.")]
        id: String,

        /// Filter by provider.
        #[arg(long_help = "Restrict results to Claude Code or Codex.")]
        #[arg(long)]
        provider: Option<Provider>,

        /// Records to skip.
        #[arg(long_help = "Start at this projected record offset. Use next_offset to continue.")]
        #[arg(long, default_value_t = 0)]
        offset: usize,

        /// Maximum records.
        #[arg(long_help = "Return up to this many projected records on the page.")]
        #[arg(long)]
        limit: Option<usize>,

        /// Previous page revision.
        #[arg(
            long_help = "Pass the revision returned by the previous page. Growth is read as of \
            that revision. Other changes fail the continuation."
        )]
        #[arg(long, value_name = "REVISION")]
        expected_revision: Option<String>,
    },
    /// Read a saved session as plain text in parts.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_TEXT))]
    Text {
        /// Session ID or unique prefix.
        #[arg(long_help = "Use a full session ID or an unambiguous prefix.")]
        id: String,

        /// Filter by provider.
        #[arg(long_help = "Restrict results to Claude Code or Codex.")]
        #[arg(long)]
        provider: Option<Provider>,

        /// Characters to skip.
        #[arg(
            long_help = "Start at this character offset. Use truncated.next_offset to continue."
        )]
        #[arg(long, default_value_t = 0)]
        offset: usize,

        /// Previous part revision.
        #[arg(
            long_help = "Pass the revision returned by the previous part. Growth is read as of \
            that revision. Other changes fail the continuation."
        )]
        #[arg(long, value_name = "REVISION")]
        expected_revision: Option<String>,
    },
    /// Bring the search index fully up to date, with no time budget.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_INDEX))]
    Index {
        /// Discard and rebuild the index.
        #[arg(long_help = "Discard the current index and build it again from the archives.")]
        #[arg(long)]
        rebuild: bool,
    },
    /// Report paths, limits, the index, and what the archives contain.
    #[command(after_long_help = crate::help::recall(crate::help::RECALL_DOCTOR))]
    Doctor,
    /// Handle provider hook payloads.
    #[command(hide = true, after_long_help = crate::help::RECALL_HOOK)]
    Hook {
        #[command(subcommand)]
        event: HookCommand,
    },
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Name the current session from a SessionStart payload.
    #[command(after_long_help = crate::help::RECALL_HOOK_START)]
    SessionStart {
        /// Provider from the hook.
        #[arg(
            long_help = "Specify the provider. If omitted, Due infers it from the transcript path."
        )]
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
        Command::Search {
            query,
            fts,
            regex,
            provider,
            project,
            origin,
            include_subagents,
            include_active,
            include_automated,
            exclude_session,
            since,
            until,
            limit,
            offset,
            archived,
            per_session,
            recent,
        } => {
            let opts = SearchOpts {
                query,
                fts,
                regex,
                provider,
                project,
                origin,
                include_subagents,
                include_active,
                include_automated,
                exclude_session,
                since,
                until,
                limit,
                offset,
                archived,
                per_session,
                order: if recent {
                    Order::Recent
                } else {
                    Order::Relevance
                },
            };
            match sessions::search(&ctx, &opts) {
                Ok(r) => output.print(&r),
                Err(e) => output.session_failure(e),
            }
        }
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
