//! The agents a `start` call may ask for.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use regia::{Agent, AnySession, Fleet, Registry, SessionError};

/// What a `start` call asks for, apart from the plugin.
#[derive(Debug, Clone)]
pub(crate) struct Spec {
    pub name: String,
    pub cwd: PathBuf,
    pub labels: BTreeMap<String, String>,
    pub resume: Option<String>,
}

/// Runs one plugin's program in a new session, without waiting for it to
/// draw its screen.
pub(crate) type Starter =
    Arc<dyn Fn(Fleet, Spec) -> BoxFuture<'static, Result<AnySession, SessionError>> + Send + Sync>;

#[derive(Clone)]
struct Entry {
    start: Starter,
    register: Arc<dyn Fn(Registry) -> Registry + Send + Sync>,
}

/// The plugins a server offers, by name. A plugin is a regia
/// [`Agent`] that a `start` call can name.
#[derive(Clone, Default)]
pub struct Plugins {
    entries: BTreeMap<String, Entry>,
}

impl fmt::Debug for Plugins {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.entries.keys()).finish()
    }
}

impl Plugins {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a plugin under the agent's own name. Every session it starts
    /// runs a clone of `agent`. A later plugin with the same name
    /// replaces an earlier one.
    pub fn with<A: Agent + Clone>(mut self, agent: A) -> Self {
        let name = agent.name().to_owned();
        let registered = agent.clone();
        let entry = Entry {
            register: Arc::new(move |registry| registry.with(registered.clone())),
            start: Arc::new(move |fleet, spec| {
                let agent = agent.clone();
                Box::pin(async move {
                    let mut starter = fleet.session(spec.name, agent).cwd(spec.cwd);
                    for (name, value) in spec.labels {
                        starter = starter.label(name, value);
                    }
                    if let Some(id) = spec.resume {
                        starter = starter.resume(id);
                    }
                    Ok(starter.spawn().await?.erase())
                })
            }),
        };
        self.entries.insert(name, entry);
        self
    }

    /// The plugin names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// A registry with every plugin's agent. Build the fleet with it, so
    /// that the fleet can open the sessions these plugins start, from
    /// this process or a later one.
    pub fn registry(&self) -> Registry {
        self.entries
            .values()
            .fold(Registry::new(), |registry, entry| {
                (entry.register)(registry)
            })
    }

    pub(crate) fn starter(&self, name: &str) -> Option<Starter> {
        self.entries.get(name).map(|entry| entry.start.clone())
    }
}

#[cfg(test)]
mod tests {
    use regia::Shell;

    use super::*;

    #[test]
    fn plugins_are_named_after_their_agents_and_fill_a_registry() {
        let plugins = Plugins::new().with(Shell::new());
        assert_eq!(plugins.names().collect::<Vec<_>>(), ["shell"]);
        assert!(plugins.starter("shell").is_some());
        assert!(plugins.starter("claude").is_none());
        let registry = plugins.registry();
        assert_eq!(registry.names().collect::<Vec<_>>(), ["shell"]);
        assert_eq!(format!("{plugins:?}"), r#"{"shell"}"#);
    }
}
