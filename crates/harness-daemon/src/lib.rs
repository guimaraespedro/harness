//! The harness daemon: owns agent PTYs, keeps their screens, serves clients on a socket.

pub mod server;
pub mod session;
pub mod vt;

pub use server::run;
