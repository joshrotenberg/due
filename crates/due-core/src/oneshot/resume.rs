use std::time::SystemTime;

use due_session::{Driver, Holders, Host, Refusal, Roots, find, status_of};

use crate::{
    result::{ErrorKind, ResumeCheckResult, RunError},
    types::Provider,
};

/// Whether to check who holds a session before resuming it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ResumeCheck {
    #[default]
    Enforce,
    Skip,
}

pub(super) fn check(
    mode: ResumeCheck,
    provider: Provider,
    id: &str,
    roots: &Roots,
    host: &dyn Host,
) -> Result<ResumeCheckResult, RunError> {
    if mode == ResumeCheck::Skip {
        return Ok(ResumeCheckResult::Skipped);
    }
    let Ok(file) = find(roots, id) else {
        return Ok(ResumeCheckResult::NotFound);
    };
    if file.provider.name() != provider.as_str() {
        return Err(RunError::invalid(format!(
            "session {id} belongs to {}; use --provider {}",
            file.provider, file.provider
        )));
    }
    let status = match Holders::read_checked(roots, host)
        .and_then(|holders| status_of(&file, &holders, SystemTime::now()))
    {
        Ok(status) => status,
        Err(error) => {
            return Ok(ResumeCheckResult::Unavailable {
                detail: error.to_string(),
            });
        }
    };
    let refusal = match status.accepts {
        Ok(Driver::Headless) => return Ok(ResumeCheckResult::Clear),
        Ok(Driver::Tui) => Refusal::OpenElsewhere,
        Err(refusal) => refusal,
    };
    Ok(ResumeCheckResult::Refused {
        reason: refusal.name(),
        state: status.state.name(),
        holder: status.holder_kind().map(str::to_owned),
    })
}

pub(super) fn busy(id: &str, reason: &str, holder: Option<&str>) -> RunError {
    let holder = holder.map_or_else(String::new, |kind| format!(", holder {kind}"));
    RunError::new(
        ErrorKind::SessionBusy,
        format!(
            "cannot resume session {id} ({reason}{holder}). Use --no-resume-check to override."
        ),
    )
}

#[cfg(test)]
mod tests;
