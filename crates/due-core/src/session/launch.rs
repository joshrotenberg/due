use std::{collections::BTreeMap, path::Path, sync::Arc};

use crate::{
    Access, CodexReportedPolicy, NativePolicy, Provider, WorkerLaunchReport, access,
    deny::DenyRules, result::RunError,
};

pub(crate) struct Launch {
    pub args: Vec<String>,
    pub vars: Option<BTreeMap<String, String>>,
    pub report: Arc<WorkerLaunchReport>,
    pub reported_policy: Option<Arc<CodexReportedPolicy>>,
}

impl Launch {
    pub fn inherited(child_depth: u64) -> Self {
        Self {
            args: Vec::new(),
            vars: None,
            report: Arc::new(WorkerLaunchReport {
                env: access::inherited_env(std::env::vars_os(), child_depth),
                deny_files: Vec::new(),
                native_policy: None,
            }),
            reported_policy: None,
        }
    }

    pub fn resolve(
        provider: Provider,
        mode: Option<Access>,
        cwd: &Path,
        managed_settings: Option<&Path>,
        child_depth: u64,
    ) -> Result<Self, RunError> {
        let Some(mode) = mode else {
            return Ok(Self::inherited(child_depth));
        };
        let parent: Vec<_> = std::env::vars_os().collect();
        let (mut args, deny_files, mut policy) = match provider {
            Provider::Claude => {
                let denies = DenyRules::for_claude(cwd, &parent, managed_settings)?;
                let (args, sandbox_enabled) =
                    access::resident_claude_args(mode, cwd, &denies.rules)?;
                let policy = NativePolicy::Claude {
                    permission_mode: access::CLAUDE_PERMISSION_MODE,
                    sandbox_enabled,
                };
                (args, denies.files, policy)
            }
            Provider::Codex => (
                access::resident_codex_args(mode),
                Vec::new(),
                NativePolicy::Codex {
                    sandbox_mode: access::codex_sandbox(mode),
                    approval_policy: access::CODEX_APPROVAL_POLICY,
                    mcp_servers_disabled: 0,
                },
            ),
        };
        let child = access::child_env(
            provider,
            parent,
            &[],
            access::ChildEnvMode::Run(crate::types::EnvMode::Filter),
            child_depth,
        );
        if let NativePolicy::Codex {
            mcp_servers_disabled,
            ..
        } = &mut policy
            && let Some(home) = access::codex_home(
                |name| child.vars.get(name).map(std::ffi::OsString::from),
                cwd,
            )
        {
            *mcp_servers_disabled = access::disable_codex_mcp(&mut args, &home);
        }
        Ok(Self {
            args,
            vars: Some(child.vars),
            report: Arc::new(WorkerLaunchReport {
                env: child.changes,
                deny_files,
                native_policy: Some(policy),
            }),
            reported_policy: None,
        })
    }
}
