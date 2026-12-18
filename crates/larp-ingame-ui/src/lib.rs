#![forbid(unsafe_code)]

pub mod anim;
pub mod bundle;
pub mod conflict;
pub mod host;
pub mod i18n;
pub mod input;
pub mod line;
pub mod paint;
pub mod restart;
pub mod settings;
pub mod shell;
pub mod showcase;
pub mod telemetry;

pub use bundle::BundleNotice;
pub use conflict::{Conflict, ConflictSet};
pub use host::{DisplayInfo, GamePauseState, HostError, OverlayHost, ToastKind};
pub use input::{
    Device, InputController, InputEvent, InputKind, Key, Owner, PadButton, PadFamily, Replay,
    Replays, Routed, Verdict,
};
pub use restart::{PendingSet, RestartTracker};
pub use settings::{SettingId, Settings, Tab, When};
pub use shell::{HudMode, OverlayShell, SheetState, ToastState, ViewMode};
pub use telemetry::{FgHealth, FrameSample, PerfStats, PerfStatus, Telemetry};
