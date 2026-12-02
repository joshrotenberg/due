use std::{
    io::{self, Read, Write},
    path::PathBuf,
};

use clap::ValueEnum;
use due_core::Provider;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Result,
    config::{self, Config, Delivery},
    findings::{Id, Status},
    process,
    state::{Definition, SessionKey, Store, Target},
};

const MAX_PAYLOAD_BYTES: u64 = 1024 * 1024;
const MAX_CONTEXT_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, ValueEnum)]
pub enum HostProvider {
    Claude,
    Codex,
}

impl From<HostProvider> for Provider {
    fn from(provider: HostProvider) -> Self {
        match provider {
            HostProvider::Claude => Self::Claude,
            HostProvider::Codex => Self::Codex,
        }
    }
}

#[derive(Deserialize)]
struct Payload {
    session_id: String,
    transcript_path: Option<PathBuf>,
    cwd: PathBuf,
    hook_event_name: Event,
}

#[derive(Deserialize)]
enum Event {
    SessionStart,
    UserPromptSubmit,
    PostToolUse,
    Stop,
    SessionEnd,
}

pub fn run(provider: Option<HostProvider>) {
    if let Ok(Some(output)) = handle(io::stdin().lock(), provider) {
        let _ = writeln!(io::stdout().lock(), "{output}");
    }
}

fn handle(input: impl Read, provider: Option<HostProvider>) -> Result<Option<Value>> {
    let mut body = Vec::new();
    input.take(MAX_PAYLOAD_BYTES + 1).read_to_end(&mut body)?;
    if body.len() as u64 > MAX_PAYLOAD_BYTES {
        return Ok(None);
    }
    let payload: Payload = serde_json::from_slice(&body)?;
    if payload.session_id.is_empty()
        || payload.session_id.len() > 1024
        || !payload
            .session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        || !payload.cwd.is_absolute()
        || !Config::load()?.hooks.enabled
    {
        return Ok(None);
    }
    let key = SessionKey {
        provider: match provider {
            Some(provider) => provider.into(),
            None => infer_provider(payload.transcript_path.as_deref())?,
        },
        id: payload.session_id,
    };
    let store = Store::new(config::state_dir()?);
    match payload.hook_event_name {
        Event::SessionStart => {
            if let Some(host) = process::host()
                && let Some(path) = payload.transcript_path.filter(|path| path.is_absolute())
            {
                store.register(
                    host,
                    &Target {
                        key,
                        transcript_path: path,
                        cwd: Some(payload.cwd),
                    },
                )?;
            }
            Ok(None)
        }
        Event::SessionEnd => {
            if let Some(host) = process::host() {
                store.unregister(host, &key)?;
            }
            Ok(None)
        }
        Event::UserPromptSubmit => deliver(&store, &key, Some("UserPromptSubmit")),
        Event::PostToolUse => deliver(&store, &key, Some("PostToolUse")),
        Event::Stop => deliver(&store, &key, None),
    }
}

fn infer_provider(path: Option<&std::path::Path>) -> Result<Provider> {
    let path = path.ok_or("pass --provider for a payload without a transcript path")?;
    if path.components().any(|part| part.as_os_str() == ".codex") {
        return Ok(Provider::Codex);
    }
    let file = due_session::SessionFile::from_path(path).ok_or("unrecognized transcript path")?;
    Ok(file.provider.name().parse()?)
}

fn deliver(store: &Store, key: &SessionKey, event: Option<&str>) -> Result<Option<Value>> {
    let mut notes = String::new();
    for id in store.ids()? {
        if !store
            .get(id)?
            .is_some_and(|definition| definition.target.key == *key)
        {
            continue;
        }
        let remaining =
            MAX_CONTEXT_BYTES.saturating_sub(notes.len() + usize::from(!notes.is_empty()));
        let Some(note) = store.update(id, false, |definition| {
            Ok((definition.target.key == *key)
                .then(|| note_for(definition, event, remaining))
                .flatten())
        })?
        else {
            continue;
        };
        if event.is_none() {
            return Ok(Some(json!({"decision":"block","reason":note})));
        }
        if !notes.is_empty() {
            notes.push('\n');
        }
        notes.push_str(&note);
    }
    Ok(event.filter(|_| !notes.is_empty()).map(|event| {
        json!({
            "hookSpecificOutput": {
                "hookEventName": event,
                "additionalContext": notes,
            }
        })
    }))
}

fn note_for(definition: &mut Definition, event: Option<&str>, limit: usize) -> Option<String> {
    let settings = &definition.settings;
    let follower = definition.id;
    let at = crate::state::now_ms();
    match (settings.delivery, event) {
        (Delivery::Push, None) => {
            let (index, record) = definition
                .findings
                .iter_mut()
                .enumerate()
                .filter(|(_, record)| {
                    record.open()
                        && !record.blocked
                        && record.finding.severity >= settings.block_severity
                })
                .max_by_key(|(_, record)| record.finding.severity)?;
            record.blocked = true;
            record.set_status(Status::Delivered, at);
            Some(record.stop_reason(Id { follower, index }))
        }
        (Delivery::Push, Some(_)) => {
            let mut notes = String::new();
            for (index, record) in definition
                .findings
                .iter_mut()
                .enumerate()
                .filter(|(_, record)| {
                    record.status() == Status::New
                        && record.finding.severity >= settings.min_severity
                })
                .take(settings.notes_per_delivery)
            {
                let note = record.push_line(Id { follower, index });
                if notes.len() + usize::from(!notes.is_empty()) + note.len() > limit {
                    break;
                }
                if !notes.is_empty() {
                    notes.push('\n');
                }
                notes.push_str(&note);
                record.set_status(Status::Delivered, at);
            }
            (!notes.is_empty()).then_some(notes)
        }
        (Delivery::Offer, Some(_)) if limit >= 128 => {
            let unread: std::collections::HashSet<_> = (definition.cursor
                ..definition.update_count())
                .map(|offset| definition.update_index(offset))
                .collect();
            let count = definition
                .findings
                .iter_mut()
                .enumerate()
                .filter(|(index, record)| {
                    unread.contains(index)
                        && record.status() == Status::New
                        && !record.offered
                        && record.finding.severity >= settings.min_severity
                })
                .map(|(_, record)| record.offered = true)
                .count();
            (count > 0).then(|| format!(
                "[seguimi] {count} new finding(s). Call updates with follower ID {} to read them.",
                definition.id
            ))
        }
        _ => None,
    }
}
