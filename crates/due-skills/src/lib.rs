//! The installed plugin, CLI and MCP server share this catalog and its bytes.

pub struct SkillFile {
    pub skill: &'static str,
    pub file: &'static str,
    pub package_path: &'static str,
    pub kind: &'static str,
    #[cfg(test)]
    build_note: Option<&'static str>,
    content: Option<&'static str>,
}

impl SkillFile {
    pub fn path(&self) -> &'static str {
        self.package_path
            .strip_prefix("plugin/due/skills/")
            .unwrap()
    }

    pub fn name(&self) -> &'static str {
        if self.file == "SKILL.md" {
            self.skill
        } else {
            self.file
                .strip_prefix("references/")
                .unwrap()
                .strip_suffix(".md")
                .unwrap()
        }
    }

    pub fn description(&self) -> &'static str {
        self.content()
            .lines()
            .find_map(|line| line.strip_prefix("description: "))
            .expect("bundled skill files have a description in frontmatter")
    }

    pub fn content(&self) -> &'static str {
        self.content.expect("installed file")
    }
}

macro_rules! file {
    ($skill:literal, $path:literal, $kind:literal) => {
        file!($skill, $path, $kind; true, None)
    };
    ($skill:literal, $path:literal, $kind:literal, $gate:meta, $note:literal) => {
        file!($skill, $path, $kind; cfg!($gate), Some($note))
    };
    ($skill:literal, $path:literal, $kind:literal; $enabled:expr, $note:expr) => {
        SkillFile {
            skill: $skill,
            file: $path,
            package_path: concat!("plugin/due/skills/", $skill, "/", $path),
            kind: $kind,
            #[cfg(test)]
            build_note: $note,
            content: if $enabled {
                Some(include_str!(concat!(
                    "../../../plugin/due/skills/",
                    $skill,
                    "/",
                    $path
                )))
            } else {
                None
            },
        }
    };
}

// Keep even disabled paths recognizable when updating an older installation.
const FILES: &[SkillFile] = &[
    file!("delegate", "SKILL.md", "tool"),
    file!("delegate", "references/run.md", "reference"),
    file!("delegate", "references/contracts.md", "reference"),
    file!("delegate", "references/observe.md", "reference"),
    file!("delegate", "references/use-cases.md", "reference"),
    file!("delegate", "references/resident.md", "reference"),
    file!("sessions", "SKILL.md", "tool"),
    file!(
        "recall",
        "SKILL.md",
        "tool",
        feature = "recall",
        "Recall builds"
    ),
    file!(
        "pilot",
        "SKILL.md",
        "tool",
        feature = "pilot",
        "Pilot builds"
    ),
    file!("setup", "SKILL.md", "tool"),
    file!(
        "setup",
        "references/mcp.md",
        "reference",
        feature = "mcp-stdio",
        "MCP builds"
    ),
    file!(
        "setup",
        "references/repl.md",
        "reference",
        all(unix, feature = "mcp-stdio"),
        "Unix MCP builds"
    ),
    file!(
        "setup",
        "references/rpc.md",
        "reference",
        feature = "rpc",
        "RPC builds"
    ),
    file!("setup", "references/overview.md", "reference"),
    file!("configure", "SKILL.md", "tool"),
    file!("configure", "references/requests.md", "reference"),
    file!("configure", "references/environment.md", "reference"),
    file!("configure", "references/providers.md", "reference"),
    file!("work-loop", "SKILL.md", "example"),
];

// Files an earlier release installed. An update removes them like disabled files.
const REMOVED: &[&str] = &["plugin/due/skills/delegate/references/profiles.md"];

// Short names of moved files that `find` still resolves.
const ALIASES: &[(&str, &str)] = &[("session", "sessions"), ("profiles", "requests")];

pub fn files() -> impl Iterator<Item = &'static SkillFile> {
    FILES.iter().filter(|file| file.content.is_some())
}

/// Package paths this build does not ship, including files of earlier layouts.
pub fn disabled_paths() -> impl Iterator<Item = &'static str> {
    FILES
        .iter()
        .filter(|file| file.content.is_none())
        .map(|file| file.package_path)
        .chain(REMOVED.iter().copied())
}

pub fn entries() -> impl Iterator<Item = &'static SkillFile> {
    files().filter(|file| file.file == "SKILL.md")
}

pub fn find(name: &str) -> Option<&'static SkillFile> {
    let name = ALIASES
        .iter()
        .find_map(|&(alias, target)| (alias == name).then_some(target))
        .unwrap_or(name);
    files().find(|f| {
        f.name() == name || f.path() == name || f.path().strip_suffix(".md") == Some(name)
    })
}

#[cfg(test)]
mod tests;
