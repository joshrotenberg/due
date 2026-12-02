use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use due_core::{Access, Effort, InteractionMode, Provider, WorkerOptions, types::parse_timeout};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{Result, findings::Severity};

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    #[default]
    Push,
    Offer,
    Quiet,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reviewer {
    #[default]
    Auto,
    Claude,
    Codex,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub reviewer: Reviewer,
    pub profile: Option<String>,
    pub binary: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub native_args: Option<Vec<String>>,
    pub focus: String,
    pub delivery: Delivery,
    pub turn_end: bool,
    pub interval_seconds: u32,
    pub tool_calls: u32,
    pub min_severity: Severity,
    pub block_severity: Severity,
    pub reviews_per_hour: u32,
    pub notes_per_delivery: usize,
    pub timeout_seconds: Option<u32>,
    pub ephemeral: Option<bool>,
    pub idle_seconds: u32,
    pub capture_diff: bool,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub auto_follow: bool,
    pub restore: bool,
    pub max_depth: u64,
    pub hooks: Hooks,
    #[serde(deserialize_with = "strict_settings")]
    pub defaults: Settings,
    profiles: BTreeMap<String, PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_follow: false,
            restore: true,
            max_depth: 0,
            hooks: Hooks::default(),
            defaults: Settings::default(),
            profiles: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hooks {
    pub enabled: bool,
}

impl Default for Hooks {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    schema_version: u32,
    provider: Option<Provider>,
    binary: Option<PathBuf>,
    model: Option<String>,
    effort: Option<Effort>,
    #[serde(default)]
    native_args: Vec<String>,
    ephemeral: Option<bool>,
    timeout: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ReviewerPlan {
    pub provider: Provider,
    #[serde(default)]
    pub selection: ReviewerSelection,
    pub profile: Option<String>,
    pub binary: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub native_args: Vec<String>,
    pub ephemeral: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerSelection {
    #[default]
    Legacy,
    Explicit,
    Profile,
    OtherProvider,
    TargetProviderFallback,
}

impl ReviewerPlan {
    pub fn worker(&self, cwd: &Path) -> Result<WorkerOptions> {
        let mut worker = WorkerOptions::new(self.provider, cwd);
        worker.binary.clone_from(&self.binary);
        worker.model.clone_from(&self.model);
        worker.effort = self.effort;
        worker.ephemeral = self.ephemeral;
        worker.interaction_mode = InteractionMode::Reject;
        worker.native_args.clone_from(&self.native_args);
        // Due's managed read policy supplies an empty MCP config for Claude.
        if worker.native_args.is_empty() {
            worker.access = Some(Access::Read);
        } else if self.provider == Provider::Claude
            && !worker
                .native_args
                .iter()
                .any(|arg| arg == "--strict-mcp-config")
        {
            worker.native_args.push("--strict-mcp-config".into());
        }
        Ok(worker.validate()?)
    }
}

fn strict_settings<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<Settings, D::Error> {
    let patch = Patch::deserialize(input)?;
    Settings::default()
        .patched(patch)
        .map_err(serde::de::Error::custom)
}

// Preserve explicit null for settings that can be cleared.
fn nullable<'de, D, T>(input: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(input).map(Some)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub reviewer: Option<Reviewer>,
    #[serde(default, deserialize_with = "nullable")]
    pub profile: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    pub binary: Option<Option<PathBuf>>,
    #[serde(default, deserialize_with = "nullable")]
    pub model: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schemars(with = "Option<EffortName>")]
    pub effort: Option<Option<Effort>>,
    #[serde(default, deserialize_with = "nullable")]
    pub native_args: Option<Option<Vec<String>>>,
    pub focus: Option<String>,
    pub delivery: Option<Delivery>,
    pub turn_end: Option<bool>,
    pub interval_seconds: Option<u32>,
    pub tool_calls: Option<u32>,
    pub min_severity: Option<Severity>,
    pub block_severity: Option<Severity>,
    pub reviews_per_hour: Option<u32>,
    pub notes_per_delivery: Option<usize>,
    #[serde(default, deserialize_with = "nullable")]
    pub timeout_seconds: Option<Option<u32>>,
    #[serde(default, deserialize_with = "nullable")]
    pub ephemeral: Option<Option<bool>>,
    pub idle_seconds: Option<u32>,
    pub capture_diff: Option<bool>,
}

impl Patch {
    pub fn changes_reviewer(&self) -> bool {
        self.reviewer.is_some()
            || self.profile.is_some()
            || self.binary.is_some()
            || self.model.is_some()
            || self.effort.is_some()
            || self.native_args.is_some()
            || self.ephemeral.is_some()
            || self.timeout_seconds.is_some()
    }
}

#[derive(JsonSchema)]
#[schemars(rename_all = "lowercase")]
#[allow(dead_code)]
enum EffortName {
    Low,
    Medium,
    High,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            reviewer: Reviewer::Auto,
            profile: None,
            binary: None,
            model: None,
            effort: None,
            native_args: None,
            focus: String::new(),
            delivery: Delivery::Push,
            turn_end: true,
            interval_seconds: 300,
            tool_calls: 15,
            min_severity: Severity::Low,
            block_severity: Severity::High,
            reviews_per_hour: 6,
            notes_per_delivery: 3,
            timeout_seconds: None,
            ephemeral: None,
            idle_seconds: 300,
            capture_diff: true,
        }
    }
}

impl Settings {
    pub fn patched(mut self, patch: Patch) -> Result<Self> {
        macro_rules! apply {
            ($($field:ident),+ $(,)?) => {$(
                if let Some(value) = patch.$field {
                    self.$field = value;
                }
            )+};
        }
        apply!(
            reviewer,
            profile,
            binary,
            model,
            effort,
            native_args,
            focus,
            delivery,
            turn_end,
            interval_seconds,
            tool_calls,
            min_severity,
            block_severity,
            reviews_per_hour,
            notes_per_delivery,
            timeout_seconds,
            ephemeral,
            idle_seconds,
            capture_diff,
        );
        self.validate()?;
        Ok(self)
    }

    fn validate(&self) -> Result<()> {
        if !(1..=20).contains(&self.notes_per_delivery)
            || self
                .timeout_seconds
                .is_some_and(|seconds| !(1..=3600).contains(&seconds))
            || self.idle_seconds == 0
            || self.reviews_per_hour > 3600
            || self.focus.len() > 4096
        {
            return Err("invalid settings: notes_per_delivery must be 1 to 20, timeout_seconds 1 to 3600, idle_seconds positive, reviews_per_hour at most 3600, and focus at most 4096 bytes".into());
        }
        Ok(())
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_at(config_path().as_deref(), true)
    }

    pub fn load_at(path: Option<&Path>, use_env: bool) -> Result<Self> {
        let mut config: Self = match path.map(read_text).transpose() {
            Ok(Some(contents)) => toml::from_str(&contents)?,
            Ok(None) => Self::default(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        if let Some(parent) = path.and_then(Path::parent) {
            for path in config.profiles.values_mut() {
                *path = parent.join(&*path);
            }
        }
        if !use_env {
            return Ok(config);
        }
        config.auto_follow = env_json("AUTO_FOLLOW")?.unwrap_or(config.auto_follow);
        config.restore = env_json("RESTORE")?.unwrap_or(config.restore);
        config.max_depth = env_json("MAX_DEPTH")?.unwrap_or(config.max_depth);
        config.hooks.enabled = env_json("HOOKS_ENABLED")?.unwrap_or(config.hooks.enabled);
        let Value::Object(mut settings) = serde_json::to_value(config.defaults)? else {
            unreachable!("settings serialize as an object");
        };
        for (key, value) in &mut settings {
            let variable = if key == "reviewer" {
                "SEGUIMI_REVIEWER_PROVIDER".to_owned()
            } else {
                format!("SEGUIMI_{}", key.to_ascii_uppercase())
            };
            let Some(raw) = env::var_os(variable) else {
                continue;
            };
            let raw = raw
                .into_string()
                .map_err(|_| "config override is not UTF-8")?;
            *value = match key.as_str() {
                "reviewer" | "delivery" | "focus" | "profile" | "binary" | "model" | "effort"
                | "min_severity" | "block_severity" => Value::String(raw),
                _ => serde_json::from_str(&raw)?,
            };
        }
        config.defaults = serde_json::from_value(Value::Object(settings))?;
        config.defaults.validate()?;
        Ok(config)
    }

    pub fn reviewer(
        &self,
        settings: &Settings,
        target: Provider,
    ) -> Result<(ReviewerPlan, Duration)> {
        let profile = settings
            .profile
            .as_deref()
            .map(|name| self.profile(name))
            .transpose()?;
        let other = match target {
            Provider::Claude => Provider::Codex,
            Provider::Codex => Provider::Claude,
        };
        let mut binary = settings
            .binary
            .clone()
            .or_else(|| profile.as_ref()?.binary.clone());
        let (provider, selection) = match (
            settings.reviewer,
            profile.as_ref().and_then(|profile| profile.provider),
        ) {
            (Reviewer::Claude, _) => (Provider::Claude, ReviewerSelection::Explicit),
            (Reviewer::Codex, _) => (Provider::Codex, ReviewerSelection::Explicit),
            (Reviewer::Auto, Some(provider)) => {
                if !WorkerOptions::provider_available(provider, binary.as_deref()) {
                    return Err(format!(
                        "Reviewer executable for {provider} from the profile was not found."
                    )
                    .into());
                }
                (provider, ReviewerSelection::Profile)
            }
            (Reviewer::Auto, None)
                if WorkerOptions::provider_available(other, binary.as_deref()) =>
            {
                (other, ReviewerSelection::OtherProvider)
            }
            (Reviewer::Auto, None) if WorkerOptions::provider_available(target, None) => {
                binary = None;
                (target, ReviewerSelection::TargetProviderFallback)
            }
            (Reviewer::Auto, None) => {
                return Err("No reviewer executable found for either claude or codex.".into());
            }
        };
        let plan = ReviewerPlan {
            provider,
            selection,
            binary,
            profile: settings.profile.clone(),
            model: settings
                .model
                .clone()
                .or_else(|| profile.as_ref()?.model.clone()),
            effort: settings.effort.or_else(|| profile.as_ref()?.effort),
            native_args: settings
                .native_args
                .clone()
                .or_else(|| profile.as_ref().map(|profile| profile.native_args.clone()))
                .unwrap_or_default(),
            ephemeral: settings
                .ephemeral
                .or_else(|| profile.as_ref()?.ephemeral)
                .unwrap_or(false),
        };
        let timeout = match settings.timeout_seconds {
            Some(seconds) => Duration::from_secs(u64::from(seconds)),
            None => profile
                .and_then(|profile| profile.timeout)
                .map(|timeout| parse_timeout(&timeout))
                .transpose()?
                .unwrap_or(Duration::from_secs(120)),
        };
        if timeout > Duration::from_secs(3600) {
            return Err("review timeout exceeds one hour".into());
        }
        Ok((plan, timeout))
    }

    fn profile(&self, name: &str) -> Result<Profile> {
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return Err("profile names must be 1 to 64 ASCII letters, digits, '-' or '_'".into());
        }
        let path = self
            .profiles
            .get(name)
            .ok_or_else(|| format!("unknown reviewer profile {name:?}"))?;
        let mut profile: Profile = serde_json::from_str(&read_text(path)?)?;
        if profile.schema_version != 1 {
            return Err("reviewer profile schema_version must be 1".into());
        }
        if let Some(binary) = &mut profile.binary
            && !binary.is_absolute()
            && binary.components().count() > 1
        {
            *binary = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(&*binary);
        }
        Ok(profile)
    }
}

fn read_text(path: &Path) -> io::Result<String> {
    const LIMIT: u64 = 1024 * 1024;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular config file",
        ));
    }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "config file exceeds 1 MiB",
        ));
    }
    Ok(text)
}

fn env_json<T: serde::de::DeserializeOwned>(name: &str) -> Result<Option<T>> {
    env::var_os(format!("SEGUIMI_{name}"))
        .map(|value| {
            let value = value
                .into_string()
                .map_err(|_| "config override is not UTF-8")?;
            Ok(serde_json::from_str(&value)?)
        })
        .transpose()
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn xdg(variable: &str, fallback: &str) -> Option<PathBuf> {
    env_path(variable).or_else(|| env_path("HOME").map(|home| home.join(fallback)))
}

pub fn state_dir() -> Result<PathBuf> {
    env_path("SEGUIMI_STATE_DIR")
        .or_else(|| xdg("XDG_STATE_HOME", ".local/state").map(|dir| dir.join("seguimi")))
        .ok_or_else(|| "set SEGUIMI_STATE_DIR, XDG_STATE_HOME or HOME".into())
}

pub fn config_path() -> Option<PathBuf> {
    env_path("SEGUIMI_CONFIG")
        .or_else(|| xdg("XDG_CONFIG_HOME", ".config").map(|dir| dir.join("seguimi/config.toml")))
}
