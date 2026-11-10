//! Shared types for harness: sessions, the daemon protocol, the adapter trait and paths.

pub mod adapter;
pub mod paths;
pub mod protocol;
pub mod session;

pub use adapter::{Adapter, LaunchOpts, SpawnSpec};
pub use protocol::{Request, Response};
pub use session::{SessionInfo, SessionState};

/// Byte the user presses to detach from an attached session (`Ctrl-]`).
pub const DETACH_BYTE: u8 = 0x1d;
