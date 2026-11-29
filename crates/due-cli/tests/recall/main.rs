#[path = "../../../due-recall/tests/recall/common/mod.rs"]
mod common;
mod doors;
#[cfg(feature = "recall-mcp-tests")]
mod live;
mod output;
mod progress;
mod readonly_search;
#[cfg(feature = "recall-mcp-tests")]
mod revision;
mod safety;
#[cfg(feature = "recall-mcp-tests")]
mod subagent_only_match;
mod surface;
mod visibility_defaults;
