use super::{ALIASES, FILES, REMOVED};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[test]
fn reference_names_are_unique_across_the_tree() {
    // Entry names, reference stems and aliases share the CLI's short-name namespace.
    let mut names: BTreeSet<_> = ALIASES.iter().map(|&(alias, _)| alias).collect();
    for file in FILES {
        assert!(
            names.insert(file.name()),
            "duplicate name at {}",
            file.path()
        );
    }
}

#[test]
fn aliases_resolve_to_their_targets() {
    for &(alias, target) in ALIASES {
        let file = FILES.iter().find(|f| f.name() == target).unwrap();
        if file.content.is_some() {
            assert_eq!(super::find(alias).unwrap().path(), file.path());
        }
    }
}

#[test]
fn removed_paths_are_gone_from_the_source_tree_and_still_managed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for &path in REMOVED {
        assert!(path.starts_with("plugin/due/skills/"), "{path}");
        assert!(
            !root.join(path).exists(),
            "{path} is still in the source tree"
        );
        assert!(FILES.iter().all(|f| f.package_path != path), "{path}");
        assert!(super::disabled_paths().any(|p| p == path), "{path}");
    }
}

#[test]
fn all_skill_cross_references_resolve() {
    // Read the full source tree even when optional files are disabled in this build.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/due/skills");
    let paths: BTreeMap<_, _> = FILES.iter().map(|f| (f.path(), f.build_note)).collect();
    let markdown_path =
        Regex::new(r"(?:skill://due/)?[\w./$~-]+\.md\b|[\w.-]+/references/[\w/-]+").unwrap();
    // Guide names can also occur as tool names. Only match them as names in
    // prose that refers the reader to a guide.
    let names = FILES
        .iter()
        .map(|f| f.name())
        .chain(ALIASES.iter().map(|&(alias, _)| alias))
        .collect::<Vec<_>>()
        .join("|");
    let named_guide = Regex::new(&format!(
        r"(?ix)
          \b(?:guides?|see|section\s+of)\s+`[\w-]+`
        | \bread\s+(?:the\s+)?`(?:{names})`
        | (?:`[\w-]+`|\b(?:{names}))\s+(?:guides?|skills?)\b
        | `(?:{names})`\s+(?:hold|cover|explain)\b
        "
    ))
    .unwrap();

    for (&source, source_note) in &paths {
        let document = fs::read_to_string(root.join(source)).unwrap();
        for found in markdown_path.find_iter(&document) {
            let path = found.as_str().trim_start_matches("skill://due/");
            // Documents in command examples and the work-loop's own working directory.
            if path.trim_start_matches('-').starts_with("$WORK/")
                || matches!(
                    path,
                    "README.md"
                        | "due-prompt.md"
                        | "assignment.md"
                        | "board.md"
                        | "inbox.md"
                        | "order.md"
                        | "$CODEX_HOME/AGENTS.md"
                        | "~/.codex/AGENTS.md"
                )
            {
                continue;
            }
            let target_note = paths
                .get(path)
                .unwrap_or_else(|| panic!("{source}: unknown skills-root path {path}"));
            if source_note.is_none()
                && let Some(note) = target_note
            {
                let after_path = document[found.end()..].trim_start_matches('`').trim_start();
                assert!(
                    after_path.starts_with(&format!("({note})")),
                    "{source}: label {path} with ({note})"
                );
            }
        }
        if let Some(hit) = named_guide.find(&document) {
            panic!("{source}: use a skills-root file path for {}", hit.as_str());
        }
    }
}
