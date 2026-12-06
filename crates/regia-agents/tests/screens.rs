//! Screens captured from Claude Code 2.1.337 and Codex 0.173.0 (ANSI), and
//! dialogs from Claude Code 2.1.335 and Codex 0.173.0 (text, kept from
//! due-session's fixtures).

use regia::agent::{Draft, Status};
use regia::pane::Screen;
use regia_agents::screen::View;

macro_rules! screen {
    ($dir:literal, $name:literal) => {
        view(include_str!(concat!("fixtures/", $dir, "/", $name)))
    };
}

fn view(text: &str) -> View {
    View::new(&Screen {
        lines: text.lines().map(str::to_owned).collect(),
        cursor: (0, 0),
        size: (100, 30),
    })
}

#[test]
fn an_empty_composer_with_a_placeholder_is_ready() {
    for (name, view) in [
        ("claude-ready", screen!("screens", "claude-ready.ansi")),
        ("claude-after", screen!("screens", "claude-after.ansi")),
        ("codex-ready", screen!("screens", "codex-ready.ansi")),
        ("codex-after", screen!("screens", "codex-after.ansi")),
    ] {
        assert_eq!(view.status(), Status::Ready, "{name}");
        assert_eq!(view.draft("hello there"), Draft::Absent, "{name}");
    }
}

#[test]
fn typed_text_is_a_draft() {
    for (name, view) in [
        ("claude-draft", screen!("screens", "claude-draft.ansi")),
        ("codex-draft", screen!("screens", "codex-draft.ansi")),
    ] {
        assert_eq!(
            view.status(),
            Status::Drafting("hello there".into()),
            "{name}"
        );
        assert_eq!(view.draft("hello there"), Draft::Exact, "{name}");
        assert_eq!(
            view.draft("hello there, and more"),
            Draft::Partial,
            "{name}"
        );
        assert_eq!(view.draft("goodbye"), Draft::Other, "{name}");
    }
}

#[test]
fn a_pasted_text_is_exact_shown_whole_or_as_a_placeholder() {
    let pasted = "line one\nline two\nline three\n";
    // Claude Code shows "[Pasted text #1 +3 lines]", Codex the lines.
    for (name, view) in [
        ("claude-paste", screen!("screens", "claude-paste.ansi")),
        ("codex-paste", screen!("screens", "codex-paste.ansi")),
    ] {
        assert_eq!(view.draft(pasted), Draft::Exact, "{name}");
        assert_ne!(view.draft("line one\nline two\n"), Draft::Exact, "{name}");
    }
}

#[test]
fn a_turn_in_progress_is_busy() {
    for (name, view) in [
        ("claude-busy", screen!("screens", "claude-busy.ansi")),
        ("codex-busy", screen!("screens", "codex-busy.ansi")),
    ] {
        assert_eq!(view.status(), Status::Busy, "{name}");
    }
}

#[test]
fn dialogs_are_named_and_choices_picked_from_the_selected_one() {
    for (name, view, kind) in [
        (
            "claude-trust",
            screen!("dialogs", "claude-trust.txt"),
            "trust",
        ),
        (
            "claude-permission-bash",
            screen!("dialogs", "claude-permission-bash.txt"),
            "permission",
        ),
        (
            "codex-trust",
            screen!("dialogs", "codex-trust.txt"),
            "trust",
        ),
        (
            "codex-permission-command",
            screen!("dialogs", "codex-permission-command.txt"),
            "permission",
        ),
    ] {
        let Status::Dialog(dialog) = view.status() else {
            panic!("{name}: {:?}", view.status());
        };
        assert_eq!(dialog.kind, kind, "{name}");
        assert!(!dialog.choices.is_empty(), "{name}");
        assert_eq!(
            regia_agents::screen::trust_choice(&dialog).is_some(),
            kind == "trust",
            "{name}"
        );
        // The first choice is selected in every one of these.
        for (i, choice) in dialog.choices.iter().enumerate() {
            let mut keys = vec!["Down"; i];
            keys.push("Enter");
            assert_eq!(choice.keys.names(), keys, "{name}");
        }
        assert!(
            view.composer().is_none() || view.dialog().is_some(),
            "{name}"
        );
    }
    let Status::Dialog(dialog) = screen!("dialogs", "claude-permission-bash.txt").status() else {
        unreachable!()
    };
    let labels: Vec<_> = dialog.choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels[0], "Yes");
    assert_eq!(labels[labels.len() - 1], "No");
}

#[test]
fn a_trust_dialog_with_unnumbered_choices_is_a_dialog() {
    let view = screen!("screens", "claude-trust.ansi");
    let Status::Dialog(dialog) = view.status() else {
        panic!("{:?}\n{}", view.status(), view.text());
    };
    assert_eq!(dialog.kind, "trust");
    let labels: Vec<_> = dialog.choices.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["No, exit", "Yes, I trust this folder"]);
    assert_eq!(
        regia_agents::screen::trust_choice(&dialog).map(|c| c.label.as_str()),
        Some("Yes, I trust this folder")
    );
    // The first is selected: Enter takes it, Down then Enter the second.
    assert_eq!(dialog.choices[0].keys.names(), ["Enter"]);
    assert_eq!(dialog.choices[1].keys.names(), ["Down", "Enter"]);
}

#[test]
fn codex_is_starting_until_its_footer_names_the_model() {
    use regia::agent::Agent;
    let screen = |text: &str| Screen {
        lines: text.lines().map(str::to_owned).collect(),
        cursor: (0, 0),
        size: (100, 30),
    };
    let codex = regia_agents::Codex::new();
    let starting = screen(include_str!("fixtures/screens/codex-starting.ansi"));
    assert_eq!(codex.classify(&starting), Status::Starting);
    let ready = screen(include_str!("fixtures/screens/codex-ready.ansi"));
    assert_eq!(codex.classify(&ready), Status::Ready);
    // The same screens read by the shared View alone.
    assert_eq!(View::new(&starting).status(), Status::Ready);
}
