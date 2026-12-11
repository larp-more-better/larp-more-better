//! Shared plumbing for every larp crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.

pub mod bench;
pub mod cache_padded;
pub mod config;
pub mod engage;
pub mod framepace;
pub mod i18n;
pub mod large_pages;
pub mod logging;
pub mod opts;
pub mod pad;
pub mod policy;
pub mod switch;

pub use cache_padded::CachePadded128;
pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

/// Native ultrawide output selected and verified by the runner before GPU startup.
pub static NATIVE_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
