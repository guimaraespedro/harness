//! MCP servers: merging the config every adapter found, and health checks with rmcp
//! (`initialize` + `tools/list`, with a timeout). Read-only: never edits MCP config, never
//! logs in.

pub mod check;
pub mod manager;
mod sse;

pub use check::{check, check_with_timeout};
pub use manager::{discover, McpManager, SessionRef};
