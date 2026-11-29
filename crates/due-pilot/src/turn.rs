use std::fs;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use due_session::{Event, Follow, Item, SessionFile, composer_line, replay};

use crate::state::{Slot, checked_path, read};
use crate::tmux::tmux_arg;
use crate::{Driver, Error, Mode, Provider, Refusal, TurnEnd};

const STEP: Duration = Duration::from_millis(200);
const QUIET: Duration = Duration::from_secs(10);
const ACCEPT: Duration = Duration::from_secs(5);
const DISCOVER_CODEX: Duration = Duration::from_secs(15);
const SETTLE: Duration = Duration::from_secs(2);

/// The turn that followed a prompt entered by say.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub session_id: Option<String>,
    pub provider: Provider,
    pub text: Option<String>,
    pub end: TurnEnd,
    pub took_s: Option<f64>,
}

pub(crate) fn open(slot: &Slot, file: Option<&SessionFile>) -> Result<bool, Error> {
    let Some(file) = file else { return Ok(false) };
    let from = slot.offset("from")?.or(slot.offset("base")?).unwrap_or(0);
    match replay(file, Some(from)) {
        Ok((_, counts)) => Ok(counts.open || counts.pending),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn normalize(prompt: &str) -> Result<String, Error> {
    let prompt = prompt.replace("\r\n", "\n").replace('\r', "\n");
    if let Some(byte) = prompt
        .bytes()
        .find(|&b| (b < 0x20 && b != b'\n' && b != b'\t') || b == 0x7f)
    {
        return Err(Error::Usage(format!(
            "A prompt cannot contain control byte 0x{byte:02X}."
        )));
    }
    if prompt.trim().is_empty() {
        return Err(Error::Usage("The prompt is empty.".into()));
    }
    Ok(prompt)
}

pub(super) fn staged(screen: &str, prompt: &str) -> bool {
    let Some(line) = composer_line(screen) else {
        return false;
    };
    let shown = line.strip_prefix(['›', '❯']).unwrap().trim_start();
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let digits = shown.trim_start_matches(|c: char| c.is_ascii_digit());
    if digits.len() < shown.len()
        && digits
            .strip_prefix('.')
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    {
        return shown.trim_end() == first;
    }
    // The script takes a substring of a Java string, measured in UTF-16 units.
    let opening: Vec<_> = first.encode_utf16().take(20).collect();
    shown.starts_with("[Pasted ")
        || (!opening.is_empty() && shown.encode_utf16().take(opening.len()).eq(opening))
}

impl Driver<'_> {
    /// Send a prompt to the composer and wait for the session file to
    /// record its turn's answer.
    pub fn say(&self, prompt: &str) -> Result<Answer, Error> {
        self.say_with(prompt, None, |_| {})
    }

    /// Follow a submitted turn until it ends or the timeout passes. Progress
    /// includes live session events and notices after ten seconds of silence.
    pub fn say_with(
        &self,
        prompt: &str,
        timeout: Option<Duration>,
        mut progress: impl FnMut(&Item),
    ) -> Result<Answer, Error> {
        self.require_tmux()?;
        let normalized = normalize(prompt)?;
        let prompt = normalized.as_str();
        let lock = self.slot.lock()?.ok_or_else(|| self.no_pilot())?;
        let pane = self.owned_pane()?;
        self.keyboard()?;
        if self.display(&self.slot, &pane, "#{pane_in_mode}")? != "0" {
            self.press(&pane, &["-X", "cancel"])?;
        }
        let view = self.capture(&self.slot, &pane)?;
        let reuse = self.reuse_draft(&view, prompt)?;

        // A prior say can be interrupted before it remembers the new rollout.
        let mut file = self.slot.file(&self.roots)?;
        if file.is_none()
            && self.slot.offset("from")?.is_some()
            && let Some(previous) = read(&self.slot.dir.join("prompt.txt"))?
        {
            file = self.slot.discover(&self.roots, &self.cwd, &previous)?;
            if let Some(file) = &file {
                self.slot.remember(file)?;
            }
        }
        if open(&self.slot, file.as_ref())? {
            return Err(self
                .slot
                .refused(
                    Refusal::TurnOpen,
                    "A turn is open. Run due pilot wait or check due pilot screen.",
                )
                .held_by("due-pilot"));
        }
        if file.is_none()
            && let Some(candidate) = self.slot.codex_rollout(&self.roots, &self.cwd, None)?
        {
            // A person may have submitted the first prompt at the keyboard.
            // Metadata alone cannot establish that the rollout is this pane's.
            let reason = if open(&self.slot, Some(&candidate))? {
                Refusal::TurnOpen
            } else {
                Refusal::OpenElsewhere
            };
            let message = format!(
                "The pilot cannot tell whether rollout {} belongs to this pane. Check the session ID. To resume that session explicitly, run due pilot stop, then due pilot start codex -r {}.",
                candidate.id, candidate.id
            );
            return Err(self.slot.refused(reason, message).held_by("codex-tui"));
        }
        let from = file
            .as_ref()
            .map(|file| file.path.metadata().map(|meta| meta.len()))
            .transpose()?
            .unwrap_or(0);
        let previous = self.slot.offset("from")?;
        let prompt_path = self.slot.dir.join("prompt.txt");
        let previous_prompt = read(&prompt_path)?;
        self.slot.write_raw("prompt.txt", prompt)?;
        let prepared = self
            .slot
            .write("from", from)
            .map_err(Error::from)
            .and_then(|()| {
                if !reuse {
                    self.prepare_paste(&pane, prompt)?;
                    // Journal the text before dispatch. A timed-out paste may have arrived.
                    self.slot.write_raw("draft.txt", prompt)?;
                }
                Ok(())
            });
        if let Err(error) = prepared {
            match previous {
                Some(previous) => self.slot.write("from", previous)?,
                None => self.slot.remove("from")?,
            }
            match previous_prompt {
                Some(previous) => self.slot.write_raw("prompt.txt", &previous)?,
                None => self.slot.remove("prompt.txt")?,
            }
            return Err(error);
        }
        if !reuse {
            self.paste(&pane)?;
            thread::sleep(Duration::from_millis(500));
        }
        self.enter(&pane, prompt)?;
        self.slot.remove("draft.txt")?;
        self.answer(from, prompt, timeout, Some(lock), &mut progress)
    }

    /// Read the answer to the last prompt sent by say. Giving up on a
    /// wait leaves the turn running, and reports an open turn.
    pub fn wait(&self, timeout: Option<Duration>) -> Result<Answer, Error> {
        self.require_tmux()?;
        let from = self.slot.offset("from")?.ok_or_else(|| {
            self.slot.refused(
                Refusal::NoSession,
                "No prompt has been sent by due pilot say.",
            )
        })?;
        let prompt = read(&self.slot.dir.join("prompt.txt"))?.unwrap_or_default();
        self.answer(from, &prompt, timeout, None, &mut |_| {})
    }

    fn reuse_draft(&self, view: &crate::Screen, prompt: &str) -> Result<bool, Error> {
        if let Some(draft) = read(&self.slot.dir.join("draft.txt"))? {
            if staged(&view.text, &draft) {
                if draft == prompt {
                    return Ok(true);
                }
                let first = draft.lines().next().unwrap_or_default();
                return Err(self.slot.refused(Refusal::NotAtPrompt, format!(
                    "An earlier prompt from Due is still in the composer and was not submitted. Its first line is {first:?}. Run the same say again to submit it, or clear it with due pilot take or due pilot key."
                )));
            }
            // A dialog can temporarily hide the draft. Reconcile it when
            // the composer is visible again.
            if view.at_prompt {
                self.slot.remove("draft.txt")?;
            }
        }
        if !view.at_prompt {
            return Err(self.not_at_prompt(view));
        }
        Ok(false)
    }

    fn prepare_paste(&self, pane: &str, prompt: &str) -> Result<(), Error> {
        let path = tmux_arg(checked_path(
            &self.slot.dir.join("prompt.txt").canonicalize()?,
        )?);
        self.server_owner(&self.slot)?;
        self.command(
            &self.slot,
            &["load-buffer", "-b", "pilot-in", &path],
            Mode::Capture,
            "load the prompt",
        )?;
        self.server_owner(&self.slot)?;
        self.keyboard()?;
        self.require_live_pane(pane)?;
        let view = self.capture(&self.slot, pane)?;
        if !view.at_prompt {
            return Err(self.not_at_prompt(&view));
        }
        if prompt.contains(['\n', '\t'])
            && self.display(&self.slot, pane, "#{bracket_paste_flag}")? != "1"
        {
            return Err(self.slot.refused(Refusal::NotAtPrompt, "The pane has bracketed paste disabled. A prompt containing a newline or tab requires bracketed paste."));
        }
        Ok(())
    }

    fn paste(&self, pane: &str) -> Result<(), Error> {
        self.command(
            &self.slot,
            &[
                "paste-buffer",
                "-p",
                "-r",
                "-d",
                "-b",
                "pilot-in",
                "-t",
                pane,
            ],
            Mode::Capture,
            "paste the prompt",
        )
        .map_err(|e| {
            e.timeout_context("A draft may be in the composer. Check due pilot screen.")
        })?;
        Ok(())
    }

    fn enter(&self, pane: &str, prompt: &str) -> Result<(), Error> {
        let timeout =
            "Enter may have been pressed. Run due pilot wait to see whether a turn started.";
        self.press_checked(pane, &["Enter"], timeout, || {
            self.keyboard()?;
            self.require_live_pane(pane)?;
            let view = self.capture(&self.slot, pane)?;
            if !staged(&view.text, prompt) {
                let message = format!(
                    "The composer does not show the expected prompt. Check due pilot screen.\n{}",
                    view.text
                );
                return Err(self.slot.refused(Refusal::NotAtPrompt, message));
            }
            Ok(())
        })
        .map_err(|mut error| {
            if let Error::Refused { message, .. } = &mut error {
                message.push_str(" The prompt is in the composer and Enter was not pressed.");
            }
            error
        })
    }

    // A wait can outlive stop/start. Only publish a discovery to the same
    // Due pilot and prompt, under the same directory lock used by say.
    fn update_wait_state(
        &self,
        token: Option<&str>,
        from: u64,
        prompt: &str,
        update: impl FnOnce() -> io::Result<()>,
    ) -> Result<bool, Error> {
        if token.is_none() {
            return Ok(true);
        }
        let _lock = match self.slot.lock() {
            Ok(Some(lock)) => lock,
            Ok(None) => return Ok(true),
            Err(error) if error.reason() == Some(Refusal::Busy) => return Ok(false),
            Err(error) => return Err(error),
        };
        if self.slot.value("server-token")?.as_deref() == token
            && self.slot.value("owner")?.as_deref() == Some("due")
            && self.slot.offset("from")? == Some(from)
            && read(&self.slot.dir.join("prompt.txt"))?.as_deref() == Some(prompt)
        {
            update()?;
        }
        Ok(true)
    }

    fn answer(
        &self,
        from: u64,
        prompt: &str,
        timeout: Option<Duration>,
        mut sender: Option<fs::File>,
        progress: &mut dyn FnMut(&Item),
    ) -> Result<Answer, Error> {
        let began = Instant::now();
        let provider = self.slot.provider()?.ok_or_else(|| self.no_pilot())?;
        let mut answer = Answer {
            session_id: self.slot.value("session-id")?,
            provider,
            text: None,
            end: TurnEnd::Open,
            took_s: None,
        };
        let token = self.slot.value("server-token")?;
        let waiting_on_draft =
            sender.is_none() && read(&self.slot.dir.join("draft.txt"))?.as_deref() == Some(prompt);
        let mut follower = None;
        let mut accepted = false;
        let mut last_write = Instant::now();
        let mut size = from;
        let mut next_quiet = QUIET;
        let mut turn = None;
        let mut saw_file = None;
        let mut gone_since = None;
        loop {
            if follower.is_none()
                && let Some(file) = self.slot.discover(&self.roots, &self.cwd, prompt)?
            {
                match Follow::open(&file, Some(from), QUIET) {
                    Ok(follow) => {
                        if sender.is_some() {
                            self.slot.remember(&file)?;
                        }
                        if sender.is_some()
                            || provider != Provider::Codex
                            || answer.session_id.is_some()
                            || self.update_wait_state(token.as_deref(), from, prompt, || {
                                self.slot.remember(&file)
                            })?
                        {
                            answer.session_id = Some(file.id);
                            follower = Some((follow, file.path));
                            saw_file = Some(Instant::now());
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some((follow, path)) = &mut follower {
                while let Some(item) = follow.next(Duration::ZERO)? {
                    progress(&item);
                    let Item::Event(event) = item else { continue };
                    match event {
                        Event::Prompt { text, .. } => {
                            accepted = true;
                            if waiting_on_draft && text == prompt.trim() {
                                // Enter may have timed out after reaching the pane.
                                self.update_wait_state(token.as_deref(), from, prompt, || {
                                    self.slot.remove("draft.txt")
                                })?;
                            }
                        }
                        Event::Started { n, .. } => {
                            if turn.replace(n).is_some() {
                                answer.end = TurnEnd::Lost;
                                return Ok(answer);
                            }
                            accepted = true;
                        }
                        Event::Ended { text, took_s, .. } if accepted => {
                            answer.text = text;
                            answer.took_s = took_s;
                            answer.end = TurnEnd::Ended;
                            return Ok(answer);
                        }
                        Event::Interrupted { took_s, .. } if accepted => {
                            answer.took_s = took_s;
                            answer.end = TurnEnd::Interrupted;
                            return Ok(answer);
                        }
                        _ => {}
                    }
                }
                // Follow reports silence once a turn starts. Also report an
                // accepted prompt stalled before the first assistant record.
                if accepted && turn.is_none() {
                    let len = fs::metadata(&*path)?.len();
                    if len != size {
                        size = len;
                        last_write = Instant::now();
                        next_quiet = QUIET;
                    } else if last_write.elapsed() >= next_quiet {
                        progress(&Item::Quiet {
                            turn: follow.counts().turns + 1,
                            idle: last_write.elapsed(),
                        });
                        next_quiet += QUIET;
                    }
                }
            }
            if accepted {
                drop(sender.take());
            }
            let left = timeout.map(|timeout| timeout.saturating_sub(began.elapsed()));
            if left == Some(Duration::ZERO) {
                return Ok(answer);
            }
            let live = self.running(&self.slot)? && !self.dead(&self.slot, &self.slot.pane()?)?;
            if live {
                gone_since = None;
            } else if gone_since.get_or_insert_with(Instant::now).elapsed() >= SETTLE {
                answer.end = TurnEnd::Lost;
                return Ok(answer);
            }
            let gave_up = match saw_file {
                Some(saw_file) => saw_file.elapsed() >= ACCEPT,
                None if provider == Provider::Codex => began.elapsed() >= DISCOVER_CODEX,
                None => began.elapsed() >= ACCEPT,
            };
            if !accepted && live && gave_up {
                let view = self.capture(&self.slot, &self.slot.pane()?)?;
                return Err(Error::failed(format!(
                    "The TUI did not accept the prompt. Check due pilot screen.\n{}",
                    view.text
                )));
            }
            thread::sleep(left.map_or(STEP, |left| left.min(STEP)));
        }
    }
}
