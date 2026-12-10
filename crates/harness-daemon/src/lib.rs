//! The harness daemon: owns agent PTYs, keeps their screens, serves clients on a socket.

pub mod chat;
pub mod checkouts;
pub mod input;
pub mod notify;
pub mod reviews;
pub mod server;
pub mod session;
pub mod store;
pub mod summary;
pub mod vt;
pub mod worktree;

pub use server::run;
