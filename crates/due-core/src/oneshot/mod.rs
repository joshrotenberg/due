//! Run one native Claude Code or Codex turn in a child process.

mod claude;
mod cleanup;
mod codex;
mod observer;
mod output;
mod policy;
mod process_table;
mod resume;
mod rollout;
mod schema;

pub use crate::access::{
    interactive_claude_args, interactive_claude_args_with_settings, interactive_codex_args,
    interactive_env, interactive_env_with, validate_env_names,
};
pub use crate::deny::managed_settings_path;
pub use crate::types::EnvMode;
use crate::{access, deny, provenance, require_utf8_path};
pub use observer::{ActivityKind, ActivityStatus, RunObserver};
pub use resume::ResumeCheck;

use std::{
    collections::BTreeMap, ffi::OsString, future::Future, path::PathBuf, sync::Arc, time::Duration,
};

use crate::{
    environment::WorkerDepth,
    result::{ErrorKind, Invocation, InvocationEnv, RunError, RunResult},
    types::{
        Access, Effort, MAX_INPUT, Provider, validate_model, validate_native_id,
        validate_native_input, validate_prompt, validate_timeout,
    },
};
use schema::Schema;

type Progress = Arc<dyn RunObserver>;

#[cfg(feature = "cli-test-fixture")]
static TEST_STOP_GRACE: std::sync::Mutex<Option<Duration>> = std::sync::Mutex::new(None);

/// Override the one-shot stop grace for this fixture process.
#[cfg(feature = "cli-test-fixture")]
pub fn set_test_stop_grace(grace: Duration) {
    *TEST_STOP_GRACE.lock().expect("test stop grace lock") = Some(grace);
}

/// Grace period between interrupting a one-shot provider and forcing it to stop.
pub fn stop_grace() -> Duration {
    #[cfg(feature = "cli-test-fixture")]
    {
        if let Some(grace) = *TEST_STOP_GRACE.lock().expect("test stop grace lock") {
            return grace;
        }
        if let Some(ms) = std::env::var("DUE_TEST_STOP_GRACE_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            return Duration::from_millis(ms);
        }
    }
    Duration::from_secs(2)
}

/// Options for a single native provider invocation.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RunOptions {
    /// Native CLI to invoke.
    pub provider: Provider,
    /// Native model name or alias, if overriding provider defaults.
    pub model: Option<String>,
    /// Requested reasoning effort, if overriding provider defaults.
    pub effort: Option<Effort>,
    /// Sandbox access to request. None uses the native configuration.
    pub access: Option<Access>,
    /// Allow network access under the provider's sandbox. Requires an access policy.
    pub net: bool,
    /// Host-selected Claude managed settings file and location of its sibling drop-ins.
    pub managed_settings: Option<PathBuf>,
    /// Caller environment variable names to pass through when using an access policy.
    pub env: Vec<String>,
    /// Environment inheritance policy when using an access policy. Defaults to filtering.
    pub env_mode: EnvMode,
    /// Working directory. None uses the caller's current directory.
    pub cwd: Option<PathBuf>,
    /// Optional provider execution budget. It must be positive and fit the monotonic clock.
    pub timeout: Option<Duration>,
    /// Path to a JSON schema to request for the final answer.
    pub schema: Option<PathBuf>,
    /// Native conversation ID to resume.
    pub resume: Option<String>,
    /// Policy for inspecting local ownership before resuming.
    pub resume_check: ResumeCheck,
    /// Request that the provider avoid persisting session history.
    pub ephemeral: bool,
    /// Resolve and report the invocation without launching the provider.
    pub dry_run: bool,
    /// Path to the provider executable, if overriding PATH lookup.
    pub binary: Option<PathBuf>,
    /// Extra arguments passed through the one-shot argument policy.
    pub native_args: Vec<String>,
}

impl RunOptions {
    /// Use the provider's defaults in the caller's working directory.
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            model: None,
            effort: None,
            access: None,
            net: false,
            managed_settings: managed_settings_path(),
            env: Vec::new(),
            env_mode: EnvMode::default(),
            cwd: None,
            timeout: None,
            schema: None,
            resume: None,
            resume_check: ResumeCheck::default(),
            ephemeral: false,
            dry_run: false,
            binary: None,
            native_args: Vec::new(),
        }
    }

    /// Return an error for malformed native arguments or conflicts with managed options.
    pub fn validate_native_args(&self) -> Result<(), RunError> {
        policy::native_args(self)
    }

    /// Return an error if the requested environment policy or pass-through is invalid.
    pub fn validate_env(&self) -> Result<(), RunError> {
        if self.access.is_none() && self.env_mode == EnvMode::Allowlist {
            return Err(RunError::invalid(
                "the environment allowlist requires an access mode",
            ));
        }
        validate_env_names(&self.env)?;
        if self.net {
            access::validate_net_env_names(&self.env)?;
        }
        if self.access.is_none() && !self.env.is_empty() {
            return Err(RunError::invalid(
                "environment pass-through requires --access or the request's access field because the environment is already inherited without an access mode",
            ));
        }
        Ok(())
    }

    /// Return an error if network access is requested without an access policy.
    pub fn validate_net(&self) -> Result<(), RunError> {
        if self.net && self.access.is_none() {
            return Err(RunError::invalid(
                "network access requires --access or the request's access field",
            ));
        }
        Ok(())
    }
}

struct Context {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub schema: Option<Schema>,
    pub filtered_vars: Option<BTreeMap<String, String>>,
    pub env_changes: InvocationEnv,
    pub denies: deny::DenyRules,
    /// Codex home in the child's environment, where its rollouts are written.
    pub codex_home: Option<PathBuf>,
}

impl Context {
    pub fn resolve<I>(run: &RunOptions, parent_env: impl FnOnce() -> I) -> Result<Self, RunError>
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        let parent: Vec<_> = parent_env().into_iter().collect();
        let depth = WorkerDepth::from_parent(&parent);
        if !run.dry_run {
            depth.check()?;
        }
        if let Some(cwd) = &run.cwd {
            require_utf8_path(cwd, "working directory")?;
        }
        if let Some(binary) = &run.binary {
            require_utf8_path(binary, "executable")?;
        }
        let original_cwd =
            std::env::current_dir().map_err(|e| RunError::io("read current directory", e))?;
        let cwd = run
            .cwd
            .as_ref()
            .unwrap_or(&original_cwd)
            .canonicalize()
            .map_err(|e| RunError::invalid(format!("invalid working directory: {e}")))?;
        require_utf8_path(&cwd, "working directory")?;
        if !cwd.is_dir() {
            return Err(RunError::invalid("--cwd must name a directory"));
        }
        let requested = run
            .binary
            .clone()
            .unwrap_or_else(|| PathBuf::from(run.provider.as_str()));
        let binary = if requested.is_absolute() {
            requested
        } else if requested.components().count() > 1 {
            original_cwd.join(requested)
        } else {
            match which::which(&requested) {
                Ok(path) => path,
                Err(_) if run.dry_run => requested,
                Err(_) => {
                    return Err(RunError::new(
                        ErrorKind::NotFound,
                        format!("{} was not found on PATH", requested.display()),
                    ));
                }
            }
        };
        require_utf8_path(&binary, "executable")?;
        let schema = run.schema.as_deref().map(Schema::load).transpose()?;
        if run.resume.is_some()
            && !run.dry_run
            && !binary
                .try_exists()
                .map_err(|error| RunError::io("inspect executable", error))?
        {
            return Err(RunError::new(
                ErrorKind::NotFound,
                format!("executable {} was not found", binary.display()),
            ));
        }
        let (filtered_vars, env_changes, denies) = if run.access.is_some() {
            let denies = if run.provider == Provider::Claude {
                deny::DenyRules::for_claude(&cwd, &parent, run.managed_settings.as_deref())?
            } else {
                deny::DenyRules::default()
            };
            let launch = if run.net {
                access::ChildEnvMode::RunWithNet(run.env_mode)
            } else {
                access::ChildEnvMode::Run(run.env_mode)
            };
            let mut child = access::child_env(
                run.provider,
                parent.iter().cloned(),
                &run.env,
                launch,
                depth.child(),
            );
            child.changes.mode = Some(run.env_mode);
            (Some(child.vars), child.changes, denies)
        } else {
            let changes = access::inherited_env(parent.iter().cloned(), depth.child());
            (None, changes, deny::DenyRules::default())
        };
        let codex_home = rollout::codex_home(
            |name| {
                if let Some(vars) = &filtered_vars {
                    return vars.get(name).map(OsString::from);
                }
                if let Some(value) = env_changes.set.get(name) {
                    return Some(value.into());
                }
                if env_changes.removed.iter().any(|removed| removed == name) {
                    return None;
                }
                parent
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            },
            &cwd,
        );
        Ok(Self {
            codex_home,
            denies,
            filtered_vars,
            env_changes,
            binary,
            cwd,
            schema,
        })
    }

    pub fn invocation(&self, args: Vec<String>, prompt: &str) -> Invocation {
        Invocation {
            binary: self.binary.clone(),
            cwd: self.cwd.clone(),
            args,
            stdin_bytes: prompt.len(),
            env: Some(self.env_changes.clone()),
        }
    }
}

/// Execute or plan one turn. Use `Arc::new(())` for buffered execution, or
/// supply an observer to receive progress from native streaming output.
/// Use a Tokio runtime with I/O and time enabled.
///
/// The returned result includes input and provider failures. If `cancel`
/// resolves during execution, the wrapper stops the child and records cancellation.
pub async fn execute<C>(
    run: &RunOptions,
    prompt: &str,
    progress: Arc<dyn RunObserver>,
    cancel: C,
) -> RunResult
where
    C: Future<Output = ()> + Send,
{
    execute_with_parent_env(run, prompt, progress, cancel, std::env::vars_os).await
}

/// Execute with a supplied parent environment for planning the child environment.
#[doc(hidden)]
pub async fn execute_with_parent_env<C, I>(
    run: &RunOptions,
    prompt: &str,
    progress: Arc<dyn RunObserver>,
    cancel: C,
    parent_env: impl FnOnce() -> I,
) -> RunResult
where
    C: Future<Output = ()> + Send,
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let result = execute_turn(run, prompt, &progress, cancel, parent_env).await;
    result
        .with_requested(
            run.model
                .as_deref()
                .filter(|model| model.len() <= MAX_INPUT),
            run.effort,
        )
        .with_schema_requested(run.schema.is_some())
}

pub(super) async fn execute_turn<C, I>(
    run: &RunOptions,
    prompt: &str,
    progress: &Progress,
    cancel: C,
    parent_env: impl FnOnce() -> I,
) -> RunResult
where
    C: Future<Output = ()> + Send,
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let validation = validate_native_input(run.model.as_deref(), &run.native_args)
        .map_err(RunError::invalid)
        .and_then(|()| run.validate_native_args())
        .and_then(|()| run.validate_net())
        .and_then(|()| run.validate_env())
        .and_then(|()| {
            validate_prompt(prompt).map_err(RunError::invalid)?;
            validate_model(run.model.as_deref()).map_err(RunError::invalid)?;
            if let Some(Err(message)) = run.resume.as_deref().map(validate_native_id) {
                Err(RunError::invalid(message))
            } else if run.resume.is_some() && run.ephemeral {
                Err(RunError::invalid("resume conflicts with ephemeral"))
            } else if let Some(timeout) = run.timeout {
                validate_timeout(timeout).map_err(RunError::invalid)
            } else {
                Ok(())
            }
        });
    let context = match validation.and_then(|()| Context::resolve(run, parent_env)) {
        Ok(context) => context,
        Err(error) => return RunResult::new(run.provider).fail(error),
    };
    if !run.dry_run && !context.denies.files.is_empty() {
        progress.deny_files(&context.denies.files);
    }
    let mut result = execute_resolved(run, &context, prompt, progress, cancel).await;
    result.env = Some(context.env_changes);
    result.deny_files = context.denies.files;
    result.access = run.access;
    result.net = run.net;
    if run.net {
        result.net_note = run
            .access
            .and_then(|mode| access::net_note(run.provider, mode));
    }
    result
}

async fn execute_resolved<C>(
    run: &RunOptions,
    context: &Context,
    prompt: &str,
    progress: &Progress,
    cancel: C,
) -> RunResult
where
    C: Future<Output = ()> + Send,
{
    let Some(id) = run.resume.as_deref() else {
        return execute_provider(run, context, prompt, progress, cancel).await;
    };
    let resume_check = match resume::check(run.resume_check, run.provider, id).await {
        Ok(check) => check,
        Err(error) => return RunResult::new(run.provider).fail(error),
    };
    let mut result = if let Some(error) = resume::refusal(run.resume_check, id, &resume_check) {
        RunResult::new(run.provider).fail(error)
    } else {
        execute_provider(run, context, prompt, progress, cancel).await
    };
    result.resume_check = Some(resume_check);
    result
}

async fn execute_provider<C>(
    run: &RunOptions,
    context: &Context,
    prompt: &str,
    progress: &Progress,
    cancel: C,
) -> RunResult
where
    C: Future<Output = ()> + Send,
{
    if !run.dry_run {
        progress.environment(&context.env_changes);
    }
    if !run.dry_run && run.net {
        progress.network_enabled();
    }
    let result = match run.provider {
        Provider::Claude => claude::execute(run, context, prompt, progress, cancel).await,
        Provider::Codex => codex::execute(run, context, prompt, progress, cancel).await,
    };
    if context.schema.is_some() {
        schema::normalize(result)
    } else {
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::Status;

    #[test]
    fn validate_env_requires_an_access_mode_for_the_allowlist() {
        let mut options = RunOptions::new(Provider::Codex);
        assert_eq!(options.env_mode, EnvMode::Filter);
        options.validate_env().unwrap();
        options.env_mode = EnvMode::Allowlist;
        assert_eq!(
            options.validate_env().unwrap_err().kind,
            ErrorKind::InvalidInput
        );
        options.access = Some(Access::Read);
        options.validate_env().unwrap();
    }

    #[test]
    fn validate_net_requires_an_access_mode_only_when_enabled() {
        let mut options = RunOptions::new(Provider::Codex);
        options.validate_net().unwrap();
        options.net = true;
        let error = options.validate_net().unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidInput);
        assert!(
            error.message.contains("--access") && error.message.contains("request's access field")
        );
        for mode in [Access::Read, Access::Edit] {
            options.access = Some(mode);
            options.validate_net().unwrap();
        }
    }

    #[test]
    fn dry_run_validates_models_and_input_limits() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let check = |options: &RunOptions, prompt: &str, accepted: bool| {
            let result = runtime.block_on(execute(
                options,
                prompt,
                Arc::new(()),
                std::future::pending(),
            ));
            if accepted {
                assert!(
                    matches!(result.status, Status::Planned),
                    "{:?}: {:?}",
                    options.provider,
                    result.error
                );
                assert!(result.invocation.is_some());
                assert!(result.error.is_none());
            } else {
                assert!(
                    matches!(result.status, Status::Failed),
                    "{:?}",
                    options.provider
                );
                assert_eq!(result.error.as_ref().unwrap().kind, ErrorKind::InvalidInput);
                assert!(result.invocation.is_none());
            }
            result
        };
        let limit = 1024 * 1024;
        for provider in [Provider::Claude, Provider::Codex] {
            let mut options = RunOptions::new(provider);
            options.dry_run = true;
            options.binary = Some(PathBuf::from("/bin/echo"));
            for model in ["", " \t\n"] {
                options.model = Some(model.into());
                check(&options, "Hi", false);
            }
            options.model = None;
            for bytes in [limit, limit + 1] {
                let value = "\u{e9}".repeat(limit / 2) + &"x".repeat(bytes - limit);
                check(&options, &value, bytes == limit);
                options.model = Some(value);
                let result = check(&options, "Hi", bytes == limit);
                if bytes > limit {
                    assert!(result.provenance.requested.unwrap().model.is_none());
                }
                options.model = None;
            }

            let (flag, prefix) = match provider {
                Provider::Claude => ("--verbose", "--append-system-prompt="),
                Provider::Codex => ("--skip-git-repo-check", "--config=developer_instructions="),
            };
            for bytes in [limit, limit + 1] {
                options.native_args = vec![
                    flag.into(),
                    format!("{prefix}{}", "x".repeat(bytes - flag.len() - prefix.len())),
                ];
                options.validate_native_args().unwrap();
                check(&options, "Hi", bytes == limit);
            }
            for count in [4096, 4097] {
                options.native_args = vec![flag.into(); count];
                options.validate_native_args().unwrap();
                check(&options, "Hi", count == 4096);
            }

            options.native_args.clear();
            options.cwd = Some(PathBuf::from("/nonexistent-due-path"));
            options.model = Some("".into());
            let result = check(&options, "Hi", false);
            assert_eq!(result.error.unwrap().message, "model must not be empty");
            options.model = None;
            let result = check(&options, &"x".repeat(limit + 1), false);
            assert_eq!(
                result.error.unwrap().message,
                "prompt must be nonempty and at most 1 MiB"
            );
        }
    }

    #[test]
    fn dry_run_rejects_resume_ids_parsed_as_native_options() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for provider in [Provider::Claude, Provider::Codex] {
            let mut options = RunOptions::new(provider);
            options.dry_run = true;
            options.binary = Some(PathBuf::from("/bin/echo"));
            for id in ["--dangerously-skip-permissions", "-c", "native\nid", " "] {
                options.resume = Some(id.into());
                let result = runtime.block_on(execute(
                    &options,
                    "Continue",
                    Arc::new(()),
                    std::future::pending(),
                ));
                assert!(
                    matches!(result.status, Status::Failed),
                    "{provider:?}, {id:?}: {:?}",
                    result.status
                );
                assert_eq!(result.error.unwrap().kind, ErrorKind::InvalidInput);
                assert!(result.invocation.is_none());
            }
            options.resume = Some("0199a1b2-thread".into());
            let result = runtime.block_on(execute(
                &options,
                "Continue",
                Arc::new(()),
                std::future::pending(),
            ));
            assert!(matches!(result.status, Status::Planned), "{provider:?}");
        }
    }

    #[test]
    fn dry_run_rejects_invalid_typed_timeouts() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for provider in [Provider::Claude, Provider::Codex] {
            let mut options = RunOptions::new(provider);
            options.dry_run = true;
            for duration in [Duration::ZERO, Duration::MAX] {
                options.timeout = Some(duration);
                let result = runtime.block_on(execute(
                    &options,
                    "Check the timeout",
                    Arc::new(()),
                    std::future::pending(),
                ));
                assert!(
                    matches!(result.status, Status::Failed),
                    "{provider:?}, {duration:?}: {:?}",
                    result.status
                );
                assert_eq!(result.error.unwrap().kind, ErrorKind::InvalidInput);
                assert!(result.invocation.is_none());
            }
        }
    }
}
