//! Shared types for harness: sessions, the daemon protocol, the adapter trait and paths.

pub mod adapter;
pub mod chat;
pub mod checkout;
pub mod config;
pub mod listing;
pub mod mcp;
pub mod modes;
pub mod paths;
pub mod protocol;
pub mod review;
pub mod session;
pub mod summary;
pub mod title;
pub mod todo;

pub use adapter::{
    program_override, shell_quote, Adapter, ChatCodec, ChatProtocol, HeadlessOpts, HookGuard,
    HookTarget, LaunchOpts, SessionHook, SpawnSpec, StatusEvent,
};
pub use mcp::{
    McpConfigSource, McpContext, McpHealth, McpReport, McpScope, McpServerConfig, McpServerInfo,
    McpTransport,
};
pub use protocol::{Request, Response};
pub use session::{
    format_age, ScreenSnapshot, SessionInfo, SessionKind, SessionState, Status, WorktreeInfo,
};
pub use summary::{SessionSummary, SummaryState};
pub use todo::{BoardFilter, Column, Todo, TodoOp};

/// Environment variables harness sets for every agent process.
pub const SESSION_ID_ENV: &str = "HARNESS_SESSION_ID";
pub const HOOK_TOKEN_ENV: &str = "HARNESS_HOOK_TOKEN";

/// The tool id of plain terminals (the `shell` adapter): `harness new shell`, `t` on the
/// dashboard.
pub const TERMINAL_TOOL: &str = "shell";

/// Byte the user presses to detach from an attached session (`Ctrl-]`).
pub const DETACH_BYTE: u8 = 0x1d;
