use std::ffi::OsString;

/// Reads a Recall setting by its unprefixed name, such as `RECORD_CHARS`.
/// The legacy prefix is accepted for settings other than `HOME`.
pub fn env_var(name: &str) -> Option<OsString> {
    lookup(name, |key| std::env::var_os(key))
}

pub(crate) fn lookup<T>(name: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    get(&format!("DUE_RECALL_{name}")).or_else(|| {
        if name == "HOME" {
            None
        } else {
            get(&format!("TROVADOR_{name}"))
        }
    })
}
