//! The harness daemon: owns agent PTYs, keeps their screens, serves clients on a socket.

pub mod input;
pub mod modes;
pub mod notify;
pub mod server;
pub mod session;
pub mod store;
pub mod vt;
pub mod worktree;

pub use server::run;
