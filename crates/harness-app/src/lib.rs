//! harness as a Mac app (M7): another client of the daemon, like the terminal dashboard.
//! The window lists every session grouped by project and shows the selected one in a live
//! terminal view (xterm.js) fed by the normal attach stream. Quitting the app never stops
//! an agent: the daemon owns them.
//!
//! The logic lives in Rust ([`model`], [`bridge`], [`notify`], [`env`](mod@env)); the page in
//! `ui/` only draws what it's sent and forwards clicks and keys.

pub mod app;
#[cfg(all(feature = "automation", target_os = "macos"))]
pub mod automation;
pub mod bridge;
pub mod catchup;
pub mod chat;
pub mod env;
pub mod files;
pub mod locate;
pub mod markdown;
pub mod mcp_page;
pub mod model;
pub mod notify;
pub mod panes;
pub mod reviews;
pub mod settings;

pub use app::run;
