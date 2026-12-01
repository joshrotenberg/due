use std::time::SystemTime;

use due_session::{
    Driver, Host, Machine, Refusal, Roots, SessionFile, State, Turn, all, status_of_checked,
};

use crate::{
    result::{ErrorKind, ResumeCheckResult, RunError},
    types::Provider,
};

/// Whether to check who holds a session before resuming it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResumeCheck {
    /// Inspect local state and refuse a session that appears to be in use.
    #[default]
    Enforce,
    /// Resume only when the local check confirms the session can accept a turn.
    Require,
    /// Ask the provider to resume without inspecting local state.
    Skip,
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

pub(super) fn exact_session(
    files: impl IntoIterator<Item = SessionFile>,
    id: &str,
) -> Option<SessionFile> {
    let uuid = is_uuid(id);
    let mut matches = files.into_iter().filter(|file| {
        if uuid {
            file.id.eq_ignore_ascii_case(id)
        } else {
            file.id == id
        }
    });
    let mut file = matches.next()?;
    // One provider may have several files for the session: a plain and a
    // compressed copy, or a newer rollout after thread/revert. Take the one
    // the provider writes.
    for other in matches {
        if other.provider != file.provider {
            return None;
        }
        if other.supersedes(&file) {
            file = other;
        }
    }
    Some(file)
}

pub(super) async fn check(
    mode: ResumeCheck,
    provider: Provider,
    id: &str,
) -> Result<ResumeCheckResult, RunError> {
    if mode == ResumeCheck::Skip {
        return Ok(ResumeCheckResult::Skipped);
    }
    let runtime = match tokio::runtime::Handle::try_current() {
        Ok(runtime) => runtime,
        Err(error) => {
            return Ok(ResumeCheckResult::Unavailable {
                detail: format!("cannot schedule resume check: {error}"),
            });
        }
    };
    let id = id.to_owned();
    runtime
        .spawn_blocking(move || {
            check_session(
                provider,
                &id,
                &Roots::from_env(),
                &Machine,
                SystemTime::now(),
            )
        })
        .await
        .unwrap_or_else(|error| {
            Ok(ResumeCheckResult::Unavailable {
                detail: format!("resume check task failed: {error}"),
            })
        })
}

fn check_session(
    provider: Provider,
    id: &str,
    roots: &Roots,
    host: &dyn Host,
    now: SystemTime,
) -> Result<ResumeCheckResult, RunError> {
    let Some(file) = exact_session(all(roots), id) else {
        return Ok(ResumeCheckResult::NotFound);
    };
    if file.provider.name() != provider.as_str() {
        let owner = file.provider;
        return Err(RunError::invalid(format!(
            "session {id} belongs to {owner}. Select that provider in RunOptions or pass --provider {owner}."
        )));
    }
    let status = match status_of_checked(&file, roots, host, now) {
        Ok(status) => status,
        Err(error) => {
            return Ok(ResumeCheckResult::Unavailable {
                detail: error.to_string(),
            });
        }
    };
    let refusal = match status.accepts {
        Ok(Driver::Headless) => return Ok(ResumeCheckResult::Clear),
        Ok(_) => Refusal::OpenElsewhere,
        Err(Refusal::TurnOpen)
            if status.state != State::Working || status.turn != Some(Turn::Open) =>
        {
            Refusal::OpenElsewhere
        }
        Err(refusal) => refusal,
    };
    Ok(ResumeCheckResult::Refused {
        reason: refusal.name(),
        state: status.state.name(),
        holder: status.holder_kind().map(str::to_owned),
    })
}

pub(super) fn refusal(
    mode: ResumeCheck,
    id: &str,
    outcome: &ResumeCheckResult,
) -> Option<RunError> {
    match outcome {
        ResumeCheckResult::Refused { reason, holder, .. } => {
            Some(busy(id, reason, holder.as_deref()))
        }
        ResumeCheckResult::NotFound if mode == ResumeCheck::Require => Some(RunError::new(
            ErrorKind::ResumeUnverified,
            format!("cannot verify session {id}: no unique match in local history"),
        )),
        ResumeCheckResult::Unavailable { detail } if mode == ResumeCheck::Require => {
            Some(RunError::new(
                ErrorKind::ResumeUnverified,
                format!("cannot verify session {id}: {detail}"),
            ))
        }
        // Require never skips; a skipped outcome is not a verification.
        ResumeCheckResult::Skipped if mode == ResumeCheck::Require => Some(RunError::new(
            ErrorKind::ResumeUnverified,
            format!("cannot verify session {id}: the check was skipped"),
        )),
        ResumeCheckResult::Clear
        | ResumeCheckResult::Skipped
        | ResumeCheckResult::NotFound
        | ResumeCheckResult::Unavailable { .. } => None,
    }
}

fn busy(id: &str, reason: &str, holder: Option<&str>) -> RunError {
    let holder = holder.map_or_else(String::new, |kind| format!(", holder {kind}"));
    RunError::new(
        ErrorKind::SessionBusy,
        format!(
            "cannot resume session {id} ({reason}{holder}). You can skip the resume check with ResumeCheck::Skip or --resume-check skip."
        ),
    )
}

#[cfg(test)]
mod tests;
