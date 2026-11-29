use std::ffi::{OsStr, OsString};

/// Reads a Recall setting by its unprefixed name, such as `RECORD_CHARS`.
/// The legacy prefix is accepted for settings other than `HOME`.
pub fn env_var(name: &str) -> Option<OsString> {
    lookup(name, |key| std::env::var_os(key))
}

pub(crate) fn lookup<T: AsRef<OsStr>>(name: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    get(&format!("DUE_RECALL_{name}"))
        .filter(|value| {
            value
                .as_ref()
                .to_str()
                .is_some_and(|value| !value.is_empty())
        })
        .or_else(|| {
            if name == "HOME" {
                None
            } else {
                get(&format!("TROVADOR_{name}")).filter(|value| !value.as_ref().is_empty())
            }
        })
}
