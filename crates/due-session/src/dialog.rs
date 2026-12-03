//! Names the dialog a provider's TUI shows in place of its prompt.
//!
//! The phrases come from screens captured by `scripts/capture-dialogs.py`. A
//! CLI update can change them, so a name is a hint and the screen is the fact.

use crate::holder::{MARKS, at_prompt, dialog_footer, is_space, screen_lines};

/// What a dialog is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    /// Whether to trust the folder.
    Trust,
    /// How to sign in, or whether to use an API key.
    Login,
    /// First-run setup, such as a color theme.
    Setup,
    /// Whether to update the CLI. Accepting it ends the session.
    Update,
    /// Which model to use.
    Model,
    /// Whether a tool call may run.
    Permission,
    /// A question from the model.
    Question,
    /// Whether to accept a plan.
    Plan,
    /// Another menu, usually opened by a slash command.
    Menu,
    /// A dialog that matches nothing known.
    Unknown,
}

impl DialogKind {
    /// The name used in results, such as `trust`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Trust => "trust",
            Self::Login => "login",
            Self::Setup => "setup",
            Self::Update => "update",
            Self::Model => "model",
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Plan => "plan",
            Self::Menu => "menu",
            Self::Unknown => "unknown",
        }
    }
}

/// A dialog and the choices it lists, in screen order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    /// What it is about.
    pub kind: DialogKind,
    /// The label of each choice, without its description.
    pub options: Vec<String>,
}

const PHRASES: &[(&str, DialogKind)] = &[
    ("i trust this folder", DialogKind::Trust),
    ("trust this folder?", DialogKind::Trust),
    ("use this api key?", DialogKind::Login),
    ("sign in with chatgpt", DialogKind::Login),
    ("select login method", DialogKind::Login),
    ("choose the text style", DialogKind::Setup),
    ("security notes:", DialogKind::Setup),
    ("update available", DialogKind::Update),
    ("try new model", DialogKind::Model),
    ("select model", DialogKind::Model),
    ("exit plan mode?", DialogKind::Plan),
    ("would you like to proceed?", DialogKind::Plan),
    ("chat about this", DialogKind::Question),
    ("do you want to proceed?", DialogKind::Permission),
    ("do you want to create", DialogKind::Permission),
    ("do you want to make this edit", DialogKind::Permission),
    ("do you want to overwrite", DialogKind::Permission),
    ("do you want to allow", DialogKind::Permission),
    (
        "would you like to run the following",
        DialogKind::Permission,
    ),
    (
        "would you like to make the following",
        DialogKind::Permission,
    ),
];

const MENU_FOOTERS: &[&str] = &[
    "esc to close",
    "esc to go back",
    "esc back",
    "esc exit",
    "to adjust",
];

/// The dialog on screen, or `None` at the prompt and on a screen with no dialog.
pub fn dialog(screen: &str) -> Option<Dialog> {
    if at_prompt(screen) {
        return None;
    }
    let lines = screen_lines(screen);
    let bottom = &lines[lines.len().saturating_sub(24)..];
    let lower: Vec<_> = bottom.iter().map(|line| line.to_lowercase()).collect();
    // The phrase nearest the bottom belongs to the dialog, not to the conversation.
    let named = lower.iter().rev().find_map(|line| {
        PHRASES
            .iter()
            .find(|(phrase, _)| line.contains(phrase))
            .map(|(_, kind)| *kind)
    });
    let menu = || {
        let footer = &lower[lower.len().saturating_sub(3)..];
        footer
            .iter()
            .any(|line| MENU_FOOTERS.iter().any(|phrase| line.contains(phrase)))
            .then_some(DialogKind::Menu)
    };
    let options = options(bottom);
    let kind = named.or_else(menu).or_else(|| {
        let footer = &bottom[bottom.len().saturating_sub(8)..];
        (!options.is_empty() || dialog_footer(footer)).then_some(DialogKind::Unknown)
    })?;
    Some(Dialog { kind, options })
}

fn options(lines: &[&str]) -> Vec<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    for (number, text) in lines.iter().rev().filter_map(|line| numbered(line)) {
        if found.last().is_some_and(|(below, _)| number + 1 != *below) {
            break;
        }
        found.push((number, text));
        if number == 1 {
            break;
        }
    }
    if found.is_empty() {
        return marked(lines);
    }
    found.into_iter().rev().map(|(_, text)| text).collect()
}

/// `❯ 2. Label   description` is option 2, `Label`.
fn numbered(line: &str) -> Option<(usize, String)> {
    let line = line
        .trim_start_matches(is_space)
        .trim_start_matches([MARKS[0], MARKS[1], '>'])
        .trim_start_matches(is_space);
    let (number, text) = line.split_once(". ")?;
    Some((number.parse().ok()?, label(text)))
}

/// Options without numbers: the marked line and its neighbors in the same column.
fn marked(lines: &[&str]) -> Vec<String> {
    let Some(at) = lines
        .iter()
        .rposition(|line| line.starts_with(is_space) && line.trim_start().starts_with(MARKS))
    else {
        return Vec::new();
    };
    let column = |line: &str| {
        line.chars()
            .take_while(|c| is_space(*c) || MARKS.contains(c) || *c == '✔')
            .count()
    };
    let same = |line: &&&str| column(line) == column(lines[at]);
    let above = lines[..at].iter().rev().take_while(same).count();
    let below = lines[at + 1..].iter().take_while(same).count();
    lines[at - above..=at + below]
        .iter()
        .map(|line| label(line))
        .collect()
}

fn label(text: &str) -> String {
    let text = text.trim_matches(|c| is_space(c) || MARKS.contains(&c) || c == '✔');
    let text = text.split("  ").next().unwrap_or(text);
    text.trim_end_matches(|c| is_space(c) || c == '✔')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::{DialogKind::*, *};

    /// Screens from Claude Code 2.1.335 and Codex 0.173.0, without blank lines.
    macro_rules! screen {
        ($name:literal) => {
            include_str!(concat!("../tests/fixtures/dialogs/", $name, ".txt"))
        };
    }

    #[test]
    fn captured_dialogs_are_named() {
        for (name, screen, kind) in [
            ("claude-trust", screen!("claude-trust"), Trust),
            ("claude-api-key", screen!("claude-api-key"), Login),
            ("claude-setup", screen!("claude-setup"), Setup),
            (
                "claude-permission-bash",
                screen!("claude-permission-bash"),
                Permission,
            ),
            (
                "claude-permission-write",
                screen!("claude-permission-write"),
                Permission,
            ),
            (
                "claude-permission-fetch",
                screen!("claude-permission-fetch"),
                Permission,
            ),
            ("claude-ask", screen!("claude-ask"), Question),
            ("claude-plan", screen!("claude-plan"), Plan),
            ("claude-slash-model", screen!("claude-slash-model"), Model),
            ("claude-slash-effort", screen!("claude-slash-effort"), Menu),
            (
                "claude-slash-permissions",
                screen!("claude-slash-permissions"),
                Menu,
            ),
            ("claude-slash-resume", screen!("claude-slash-resume"), Menu),
            ("codex-login", screen!("codex-login"), Login),
            ("codex-trust", screen!("codex-trust"), Trust),
            ("codex-update", screen!("codex-update"), Update),
            ("codex-model-upgrade", screen!("codex-model-upgrade"), Model),
            (
                "codex-permission-command",
                screen!("codex-permission-command"),
                Permission,
            ),
            (
                "codex-permission-edit",
                screen!("codex-permission-edit"),
                Permission,
            ),
            ("codex-slash-model", screen!("codex-slash-model"), Model),
            (
                "codex-slash-permissions",
                screen!("codex-slash-permissions"),
                Menu,
            ),
            ("codex-slash-resume", screen!("codex-slash-resume"), Menu),
        ] {
            assert_eq!(dialog(screen).map(|found| found.kind), Some(kind), "{name}");
        }
    }

    #[test]
    fn errors_and_open_questions_at_the_prompt_are_not_dialogs() {
        for screen in [
            screen!("claude-err401"),
            screen!("claude-err529"),
            screen!("codex-err401"),
            screen!("codex-ask"),
            "",
            "Starting\n",
        ] {
            assert_eq!(dialog(screen), None, "{screen}");
        }
    }

    #[test]
    fn options_are_read_with_and_without_numbers() {
        let options = |screen| dialog(screen).unwrap().options;
        assert_eq!(
            options(screen!("claude-trust")),
            ["No, exit", "Yes, I trust this folder"]
        );
        assert_eq!(
            options(screen!("claude-api-key")),
            ["Yes", "No (recommended)"]
        );
        assert_eq!(
            options(screen!("claude-ask")),
            ["Red", "Blue", "Type something.", "Chat about this"]
        );
        assert_eq!(
            options(screen!("codex-trust")),
            ["Trust and continue", "Back to Agent Command Center"]
        );
        assert_eq!(
            options(screen!("codex-update"))[1..],
            ["Skip", "Skip until next version"]
        );
        assert_eq!(
            options(screen!("claude-slash-model"))[0],
            "Default (recommended)"
        );
        assert_eq!(options(screen!("claude-setup")).len(), 7);
    }

    #[test]
    fn an_unfamiliar_dialog_is_unknown() {
        let found = dialog("Pick a pet\n ❯ 1. Cat\n   2. Dog\n Enter to confirm\n").unwrap();
        assert_eq!(found.kind, Unknown);
        assert_eq!(found.options, ["Cat", "Dog"]);
    }
}
