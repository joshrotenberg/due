#[path = "../../../due-recall/tests/recall/common/mod.rs"]
mod common;
mod doors;
mod find;
mod hook;
#[cfg(feature = "mcp-stdio")]
mod live;
mod output;
mod progress;
mod readonly_search;
#[cfg(feature = "mcp-stdio")]
mod revision;
mod safety;
#[cfg(feature = "mcp-stdio")]
mod subagent_only_match;
mod surface;
mod visibility_defaults;
