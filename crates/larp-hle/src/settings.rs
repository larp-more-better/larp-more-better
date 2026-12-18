//! The layer's settings for the title (`larp_game::settings`): the
//! settings file beside the saves, the values it gives put into the
//! title's settings blocks at the title's own points, and the menu over
//! the game that changes them (F10, [`input`]).
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`larp_game::settings::When::Reset`).

mod extra;
mod file;
mod look;
mod menu;
mod overlay;
mod share;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use larp_game::hooks::SettingsManager;
use larp_game::settings::{BLOCK_SIZE, Kind, Page, SETTINGS, Setting, Target, When, size, size_of};
use larp_gpu::overlay::ingame;

pub use menu::{
    BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, TOGGLE, UP, from_pad, input,
    full_asked, input_with_keys, is_open, open_asked_full,
};
pub use overlay::{OverlaySettings, overlay_boot};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
}

impl Opt {
    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
    }

    /// When a change takes effect in this run. One of the layer's own
    /// options does not go through the title's settings manager.
    fn when(&self, live: bool) -> When {
        match self.def.when {
            _ if matches!(self.def.target, Target::HudPlacement | Target::HudScale)
                && larp_gpu::hud_layout::virtual_hud() =>
            {
                if larp_gpu::hud_layout::live() {
                    When::Reset
                } else {
                    When::Start("the experimental HUD frame reset is unavailable")
                }
            }
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale | Target::RrScale | Target::RrPreset) && !larp_gpu::dlss::live() => {
                When::Start("neither DLSS nor FSR is there, or no hook of the title's frame reset")
            }
            When::Now
                if self.def.target == Target::FrameGenerator
                    && (is_skodar_pick(self.def, self.wanted) || is_skodar_pick(self.def, self.running)) =>
            {
                When::Start("Skodar hooks Streamline before the host device is made")
            }
            When::Now | When::Reset if TESSELLATION.contains(&self.def.key) => {
                When::Start("tessellation changes require a restart to avoid geometry corruption")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => self.def.choices[i].text.to_owned(),
            None if self.def.key == "tree_tessellation_enabled" => "default (off)".to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None if self.def.key == "taa" && larp_gpu::dlss::external_active() && !keep_game_taa() => {
                "default (0)".to_owned()
            }
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// Display text for the F10 overlay menu (localised, unlike [`Self::text`]).
    fn display_text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => display_choice(self.def.target, self.def.choices[i].text),
            None if self.def.key == "tree_tessellation_enabled" => {
                let default = larp_core::i18n::text("menu.value.default");
                format!("{default} ({})", display_choice(self.def.target, "off"))
            }
            None if let Some(ours) = self.def.target.layer_default() => {
                let default_word = larp_core::i18n::text("menu.value.default");
                let ours_label = match self.def.target {
                    Target::Upscaler | Target::FrameGenerator => {
                        larp_core::i18n::text("menu.default.dlss_or_fsr").to_owned()
                    }
                    _ => display_choice(self.def.target, ours),
                };
                format!("{default_word} ({ours_label})")
            }
            None => {
                let title_word = larp_core::i18n::text("menu.value.title");
                match self.title {
                    Some(v) => format!("{title_word} ({})", self.number(v)),
                    None => title_word.to_owned(),
                }
            }
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// Whether the F10 settings menu overlay is currently open (lock-free read).
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// Whether the previous settings menu (not the in-game overlay) is open.
pub fn legacy_open() -> bool {
    menu_open()
}

pub(super) fn menu_open() -> bool {
    MENU_OPEN.load(Ordering::Relaxed)
}

pub(super) fn set_menu_open(open: bool) {
    MENU_OPEN.store(open, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) struct MenuProbe(State);

#[cfg(test)]
impl MenuProbe {
    pub(crate) fn new() -> Self {
        let opts = SETTINGS.iter().map(|def| Opt { def, wanted: None, running: None, queued: None, title: None, env: None }).collect();
        let path = std::env::temp_dir().join(format!("larp-menu-probe-{}", std::process::id())).join("settings.ini");
        Self(State { path, file: file::File::parse(""), opts, menu: menu::Menu::default(), manager: None, live: true, applied: false })
    }

    pub(crate) fn hand_over(&mut self) -> bool {
        menu::open_full(&mut self.0);
        true
    }

    pub(crate) fn poll(&mut self, held: u32) -> bool {
        menu::step(&mut self.0, held, held != 0, &[])
    }

    pub(crate) fn open(&self) -> bool {
        self.0.menu.open
    }
}

/// Whether the title's settings manager update condition is hooked (live changes + per-frame hooks).
static LIVE: AtomicBool = AtomicBool::new(false);
/// Requested world `lod_scale` as f32 bits (`0` = none asked).
static LOD_WANT: AtomicU32 = AtomicU32::new(0);
/// Image address of the title's world LOD scale global (`0` until `lod_scale_at` sets it).
static LOD_SCALE_AT: AtomicUsize = AtomicUsize::new(0);
/// Number of LOD-scale restorations logged this run (capped at 16).
static LOD_SAID: AtomicU8 = AtomicU8::new(0);
/// `rt_local_shadows` at the title's first apply + 1 (`0` = not applied yet; `1` = booted off/low).
/// Turning `rt_local_shadows` on mid-run when its pool booted with 1 slot causes an OOB read crash.
static RT_LOCAL_BOOT: AtomicU32 = AtomicU32::new(0);

fn rt_local_booted_off() -> bool {
    RT_LOCAL_BOOT.load(Ordering::Relaxed) == 1
}

/// Whether the title's own TAA pass stays on while DLSS/FSR upscales (default ON to preserve
/// camera jitter). `LARP_BYPASS_GAME_TAA=1` or `LARP_KEEP_GAME_TAA=0` disables it.
fn parse_keep_game_taa(bypass: Option<&str>, keep: Option<&str>) -> bool {
    let yes = |v: &str| ["1", "true", "on", "yes"].iter().any(|w| v.trim().eq_ignore_ascii_case(w));
    let no = |v: &str| ["0", "false", "off", "no"].iter().any(|w| v.trim().eq_ignore_ascii_case(w));
    !(bypass.is_some_and(yes) || keep.is_some_and(no))
}

fn keep_game_taa() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| {
        parse_keep_game_taa(
            std::env::var("LARP_BYPASS_GAME_TAA").ok().as_deref(),
            std::env::var("LARP_KEEP_GAME_TAA").ok().as_deref(),
        )
    })
}

fn gi_ultra_allowed(opt_in: Option<&str>) -> bool {
    opt_in.is_some_and(|v| v.trim() == "1")
}

/// Holds `global_illumination_quality` at High even when `rtultra::q3_ready()` is true
/// unless `LARP_RT_GI_ULTRA=1` is explicitly set (prevents outdoor white fog at Ultra GI).
fn clamp_gi_ultra(
    written: Option<f64>,
    title: Option<f64>,
    gi_ultra_free: bool,
    _q3_ready: bool,
) -> Option<f64> {
    if !gi_ultra_free && written.or(title).is_some_and(|v| v >= 3.0) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       global_illumination_quality Ultra held at High: above it outdoor white fog appears (LARP_RT_GI_ULTRA=1 overrides)");
        });
        return Some(2.0);
    }
    written
}

fn env_flag_on(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("yes")
    })
}

fn env_flag_off(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "0"
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("no")
    })
}

/// Opt-in clamp for `directional_shadow_quality` (#96): default passes through;
/// `LARP_SUN_SHADOWS_MEDIUM=1` (or legacy `LARP_SUN_SHADOWS_ABOVE_MEDIUM=0`) holds at Medium.
fn sun_shadows_clamped(hold_medium: Option<&str>, above_medium: Option<&str>) -> bool {
    env_flag_on(hold_medium) || env_flag_off(above_medium)
}

/// Opt-in clamp for `shadow_soft_shadows` (#96): default passes through;
/// `LARP_SOFT_SHADOWS_LOW=1` (or legacy `LARP_SOFT_SHADOWS_ABOVE_LOW=0`) holds at Low.
fn soft_shadows_clamped(hold_low: Option<&str>, above_low: Option<&str>) -> bool {
    env_flag_on(hold_low) || env_flag_off(above_low)
}

/// Safety clamps preventing broken retail Ultra settings from corrupting visuals (glowing hair,
/// vanishing trees, magenta face noise, blocky lamp tiles, white GI fog), plus opt-in shadow
/// clamps (`LARP_SOFT_SHADOWS_LOW=1`, `LARP_SUN_SHADOWS_MEDIUM=1`).
#[allow(clippy::too_many_arguments)]
fn clamp_ultra_setting(
    key: &str,
    written: Option<f64>,
    title: Option<f64>,
    sun_free: bool,
    sun_shadows_clamp: bool,
    soft_shadows_clamp: bool,
    trees_free: bool,
    thin_free: bool,
    local_free: bool,
    gi_ultra_free: bool,
) -> Option<f64> {
    if !sun_free && key == "rt_directional_shadows" && written.or(title).is_some_and(|v| v > 0.0) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       rt_directional_shadows held at Low: above it hair glows in sunlight (LARP_RT_SUN_ABOVE_LOW=1 lets it run)");
        });
        return Some(0.0);
    }
    if sun_shadows_clamp && key == "directional_shadow_quality" && written.or(title).is_some_and(|v| v > 1.0) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       directional_shadow_quality held at Medium (LARP_SUN_SHADOWS_MEDIUM=1 / LARP_SUN_SHADOWS_ABOVE_MEDIUM=0)");
        });
        return Some(1.0);
    }
    if key == "global_illumination_quality" {
        return clamp_gi_ultra(written, title, gi_ultra_free, crate::rtultra::q3_ready());
    }
    if soft_shadows_clamp && key == "shadow_soft_shadows" && written.or(title).is_some_and(|v| v > 0.0) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       shadow_soft_shadows held at Low (LARP_SOFT_SHADOWS_LOW=1 / LARP_SOFT_SHADOWS_ABOVE_LOW=0)");
        });
        return Some(0.0);
    }
    if !trees_free
        && matches!(key, "tree_quality" | "imposter_quality")
        && let (Some(w), Some(t)) = (written, title)
        && w > t
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       {key} held at the title's own ({t}): trees vanish above it (LARP_TREES_ABOVE_RETAIL=1 lets it run)");
        });
        return Some(t);
    }
    if !thin_free
        && key == "alpha_transmission"
        && let (Some(w), Some(t)) = (written, title)
        && w > t
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       alpha_transmission held at the title's own ({t}): faces fill with coloured noise above it (LARP_THIN_LIGHT_ABOVE_RETAIL=1 lets it run)");
        });
        return Some(t);
    }
    if !local_free
        && key == "rt_local_shadows"
        && let (Some(w), Some(t)) = (written, title)
        && w > t
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            println!("settings       rt_local_shadows held at the title's own ({t}): local lights cast blocky tiles above it (LARP_RT_LOCAL_SHADOWS_ABOVE_RETAIL=1 lets it run)");
        });
        return Some(t);
    }
    written
}

fn floor(key: &str, written: Option<f64>, title: Option<f64>) -> Option<f64> {
    static SUN_FREE: OnceLock<bool> = OnceLock::new();
    static SUN_SHADOWS_CLAMP: OnceLock<bool> = OnceLock::new();
    static SOFT_SHADOWS_CLAMP: OnceLock<bool> = OnceLock::new();
    static TREES_FREE: OnceLock<bool> = OnceLock::new();
    static THIN_FREE: OnceLock<bool> = OnceLock::new();
    static LOCAL_FREE: OnceLock<bool> = OnceLock::new();
    static GI_ULTRA_FREE: OnceLock<bool> = OnceLock::new();
    let sun_free = *SUN_FREE.get_or_init(|| std::env::var("LARP_RT_SUN_ABOVE_LOW").is_ok_and(|v| v.trim() == "1"));
    let sun_shadows_clamp = *SUN_SHADOWS_CLAMP.get_or_init(|| {
        sun_shadows_clamped(
            std::env::var("LARP_SUN_SHADOWS_MEDIUM").ok().as_deref(),
            std::env::var("LARP_SUN_SHADOWS_ABOVE_MEDIUM").ok().as_deref(),
        )
    });
    let soft_shadows_clamp = *SOFT_SHADOWS_CLAMP.get_or_init(|| {
        soft_shadows_clamped(
            std::env::var("LARP_SOFT_SHADOWS_LOW").ok().as_deref(),
            std::env::var("LARP_SOFT_SHADOWS_ABOVE_LOW").ok().as_deref(),
        )
    });
    let trees_free = *TREES_FREE.get_or_init(|| std::env::var("LARP_TREES_ABOVE_RETAIL").is_ok_and(|v| v.trim() == "1"));
    let thin_free = *THIN_FREE.get_or_init(|| std::env::var("LARP_THIN_LIGHT_ABOVE_RETAIL").is_ok_and(|v| v.trim() == "1"));
    let local_free = *LOCAL_FREE.get_or_init(|| std::env::var("LARP_RT_LOCAL_SHADOWS_ABOVE_RETAIL").is_ok_and(|v| v.trim() == "1"));
    let gi_ultra_free = *GI_ULTRA_FREE.get_or_init(|| gi_ultra_allowed(std::env::var("LARP_RT_GI_ULTRA").ok().as_deref()));
    clamp_ultra_setting(
        key,
        written,
        title,
        sun_free,
        sun_shadows_clamp,
        soft_shadows_clamp,
        trees_free,
        thin_free,
        local_free,
        gi_ultra_free,
    )
}

/// Depth of field live toggle state (#39 / #108): default `on`, initialized from
/// `LARP_DOF` (or saved menu/settings value) and wired to `larp_gpu::dof::set_enabled`
/// through [`set_dof_change_hook`].
static DOF_ENABLED: AtomicBool = AtomicBool::new(true);
static DOF_INIT: AtomicBool = AtomicBool::new(false);
static DOF_HOOK: Mutex<Option<fn(bool)>> = Mutex::new(None);

pub(super) fn parse_dof_value(raw: &str) -> Option<bool> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("on")
        || t == "1"
        || t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("yes")
        || t.eq_ignore_ascii_case("default")
    {
        Some(true)
    } else if t.eq_ignore_ascii_case("off")
        || t == "0"
        || t.eq_ignore_ascii_case("false")
        || t.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

fn ensure_dof_init() {
    if !DOF_INIT.swap(true, Ordering::AcqRel)
        && let Some(on) = std::env::var("LARP_DOF").ok().as_deref().and_then(parse_dof_value)
    {
        DOF_ENABLED.store(on, Ordering::Release);
    }
}

/// Whether Depth of Field rendering is enabled (`on` by default, initialized from `LARP_DOF`).
pub fn dof_enabled() -> bool {
    ensure_dof_init();
    DOF_ENABLED.load(Ordering::Acquire)
}

/// Updates Depth of Field live and notifies the registered change hook if set.
pub fn set_dof_enabled(on: bool) {
    DOF_INIT.store(true, Ordering::Release);
    DOF_ENABLED.store(on, Ordering::Release);
    let hook = *DOF_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hook) = hook {
        hook(on);
    }
}

/// Registers a callback invoked immediately with the current Depth of Field state
/// and on every subsequent F10/import toggle (integration hook for `larp_gpu::dof::set_enabled`).
pub fn set_dof_change_hook(hook: fn(bool)) {
    *DOF_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    hook(dof_enabled());
}

fn effective_block_value(
    key: &str,
    explicit: Option<f64>,
    external_upscaler_active: bool,
    keep_taa: bool,
    title: Option<f64>,
) -> Option<f64> {
    if key == "tree_tessellation_enabled" && explicit.is_none() {
        static NOTE: std::sync::Once = std::sync::Once::new();
        NOTE.call_once(|| println!(
            "settings       tree_tessellation_enabled defaulted to off (can cause flickering trees; set tree_tessellation_enabled = on in settings.ini or F10 to enable)"
        ));
        return Some(0.0);
    }
    if explicit.is_some() {
        return floor(key, explicit, title);
    }
    if key == "taa" && external_upscaler_active && !keep_taa {
        return Some(0.0);
    }
    floor(key, None, title)
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn output_size_alias(text: &str) -> &str {
    let t = text.trim();
    if t.eq_ignore_ascii_case("4k") || t.eq_ignore_ascii_case("2160p") {
        "3840x2160"
    } else if t.eq_ignore_ascii_case("1440p") {
        "2560x1440"
    } else if t.eq_ignore_ascii_case("1080p") {
        "1920x1080"
    } else if t.eq_ignore_ascii_case("936p") {
        "1664x936"
    } else if t.eq_ignore_ascii_case("720p") {
        "1280x720"
    } else {
        t
    }
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    let value = value.trim();
    if value.is_empty() || value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    let lookup = if matches!(s.target, Target::OutputSize { .. }) {
        output_size_alias(value)
    } else if s.key == "bvh_quality" && value.eq_ignore_ascii_case("ultra_plus") {
        "ultra+"
    } else {
        value
    };
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(lookup))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok().filter(|n| n.is_finite())?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    let text = if matches!(s.target, Target::OutputSize { .. }) {
        ["LARP_NATIVE_OUTPUT", "LARP_NATIVE_SIZE", var]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())?
    } else {
        std::env::var(var).ok()?
    };
    match env_value(s, &text) {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

pub fn env_value(s: &Setting, text: &str) -> Option<f64> {
    match s.target {
        // One of the option's own values, by its text (as `settings.ini`
        // takes it), or a part of the output's size.
        Target::UpscalerScale | Target::RrScale => {
            let t = text.trim();
            s.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.33..=1.0).contains(v)))
        }
        Target::Field { .. } => {
            let t = text.trim();
            if s.key == "frame_rate" && (t == "0" || t.eq_ignore_ascii_case("unlimited")) {
                Some(1000.0)
            } else {
                t.parse::<u32>()
                    .ok()
                    .filter(|r| (1..=1000).contains(r))
                    .map(f64::from)
            }
        }
        // One of the option's own values, by its text, or its number; off
        // (`off` or `0`) also leaves the title's upscaler unhooked
        // (`larp_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" => Some(3.0),
            "4" => Some(4.0),
            "5" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::RrPreset => match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" | "0" => Some(0.0),
            "d" | "4" => Some(4.0),
            "e" | "5" => Some(5.0),
            "f" | "6" => Some(6.0),
            _ => None,
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        Target::Exposure => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (-2.0..=2.0).contains(v)),
        },
        Target::TextureBias => match text.trim() {
            t if t.eq_ignore_ascii_case("auto") => Some(-1.0),
            t => t.parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..=2.0).contains(v)),
        },
        Target::HdrTonemap { field: 0 } => {
            let t = text.trim().to_ascii_lowercase();
            if t == "off" {
                Some(-1.0)
            } else {
                larp_gpu::tonemap::tone_mapper_of(&t)
                    .map(f64::from)
                    .or_else(|| t.parse::<f64>().ok().filter(|v| (-1.0..=6.0).contains(v)))
            }
        }
        Target::HdrTonemap { field: 1 } => match text.trim() {
            t if t.eq_ignore_ascii_case("display") || t == "0" => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (100.0..=10000.0).contains(v)),
        },
        Target::HdrTonemap { field: 2 } => text.trim().parse::<f64>().ok().filter(|v| (80.0..=500.0).contains(v)),
        Target::HdrTonemap { field: 4 } => text.trim().parse::<f64>().ok().filter(|v| v.is_finite() && (0.05..=8.0).contains(v)),
        Target::HdrTonemap { field: 10 | 11 | 12 | 20 | 21 | 22 } => {
            text.trim().parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
        }
        Target::HdrTonemap { field: 13 | 14 } => {
            text.trim().parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..=2.0).contains(v))
        }
        Target::HdrTonemap { field: 16 } => text.trim().parse::<f64>().ok().filter(|v| (1.0..=500.0).contains(v)),
        Target::HdrTonemap { field: 17 } => match text.trim() {
            "0" => Some(0.0),
            "2.2" | "1" => Some(1.0),
            "2.4" | "2" => Some(2.0),
            _ => None,
        },
        Target::HdrTonemap { field: 18 } => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            _ => None,
        },
        Target::HdrTonemap { field: 19 | 23 } => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            _ => None,
        },
        Target::HdrTonemap { .. } => text.trim().parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..=4.0).contains(v)),
        Target::VramLimit => match text.trim() {
            t if t.eq_ignore_ascii_case("off") || t == "0" => Some(0.0),
            t => t
                .trim_end_matches('%')
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| (50.0..=90.0).contains(v)),
        },
        // One of the option's own values, by its text.
        Target::HudPlacement | Target::HudScale | Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three, 5 four, 6 five.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            "5" => Some(4.0),
            "6" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`) or shorthand (`1440p`).
        Target::OutputSize { .. } => {
            let key = output_size_alias(text);
            s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(key)).map(|c| c.value)
        }
        // The levels down, 0 to 2 (0 or 1 for a switch), or one of the
        // option's own values.
        Target::TextureDetail | Target::FirstPerson => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::NvapiCvv => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(0.0),
            "1" | "on" | "true" | "yes" => Some(1.0),
            _ => None,
        },
        Target::Language => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
                Some(-1.0)
            } else {
                larp_core::i18n::language_tag(trimmed)
                    .and_then(|tag| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(tag)))
                    .map(|c| c.value)
            }
        }
    }
}

pub fn env_numbers(s: &Setting) -> Option<std::ops::RangeInclusive<u32>> {
    match s.target {
        Target::Field { .. } if s.key == "frame_rate" => Some(0..=1000),
        Target::Field { .. } => Some(1..=1000),
        _ => None,
    }
}

pub fn env_takes_every_choice(s: &Setting) -> bool {
    s.env.is_some() && s.choices.iter().all(|c| env_value(s, c.text).is_some_and(|v| (v - c.value).abs() < 1e-4))
}

pub fn env_locks(s: &Setting) -> bool {
    !matches!(s.target, Target::HdrTonemap { .. } | Target::TextureBias)
}

const TESSELLATION: [&str; 3] = ["tessellation", "tree_tessellation_enabled", "water_tessellation_quality"];

pub fn section_of(page: larp_game::settings::Page) -> &'static str {
    file::section(page)
}

pub fn restarts_title(s: &Setting) -> bool {
    TESSELLATION.contains(&s.key) || s.choices.iter().any(|c| c.text == "skodar")
}

fn is_skodar_pick(def: &Setting, pick: Pick) -> bool {
    pick.is_some_and(|i| def.choices.get(i).is_some_and(|c| c.text == "skodar"))
}

/// Startup application phase for layer options: options that decide how the host
/// device / Streamline interposer is created (`FrameGenerator`, `NvapiCvv`) MUST
/// be applied before any option that touches upscaler/sampler state.
fn startup_apply_rank(target: Target) -> u8 {
    match target {
        Target::FrameGenerator | Target::NvapiCvv => 0,
        _ => 1,
    }
}

fn choice_pick(def: &Setting, value: f64) -> Pick {
    def.choices
        .iter()
        .position(|c| (c.value - value).abs() < 1e-4)
}

/// Seeds a live-editable (`!env_locks`) layer option from its startup environment
/// variable while clearing `o.env` so the option stays editable via F10.
///
/// Precedence:
/// - `Target::TextureBias`: `LARP_TEXTURE_BIAS=auto` (`< 0.0`) is the launcher default
///   and never overwrites a saved `settings.ini` override; any explicit manual offset
///   (`>= 0.0`) overrides `settings.ini` for this run while keeping F10 unlocked.
/// - `Target::HdrTonemap`: `LARP_HDR_*` seeds startup only when `settings.ini` has no
///   saved override (`o.wanted.is_none()`), preserving saved F10 tweaks over launcher defaults.
///
/// Returns the exact startup float when seeded (preserving off-grid numeric env values
/// without quantizing them to `choices`), updating `o.wanted` when an exact choice exists.
fn seed_unlocked_env_value(o: &mut Opt) -> Option<f64> {
    if env_locks(o.def) {
        return None;
    }
    let (_, v) = o.env.take()?;
    match o.def.target {
        Target::TextureBias => {
            if v >= 0.0 {
                o.wanted = choice_pick(o.def, v);
                Some(v)
            } else {
                None
            }
        }
        Target::HdrTonemap { .. } => {
            if o.wanted.is_none() {
                o.wanted = choice_pick(o.def, v);
                Some(v)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn apply_startup_with(opts: &mut [Opt], mut apply: impl FnMut(Target, Option<f64>)) {
    let mut seeded: Vec<Option<f64>> = Vec::with_capacity(opts.len());
    for o in opts.iter_mut() {
        let seed = seed_unlocked_env_value(o);
        o.running = o.wanted;
        seeded.push(seed);
    }
    let mut order: Vec<usize> = (0..opts.len()).collect();
    order.sort_by_key(|&i| startup_apply_rank(opts[i].def.target));
    for i in order {
        let o = &opts[i];
        let value = seeded[i].or_else(|| o.written());
        if o.def.target != Target::Language || value.is_some() {
            apply(o.def.target, value);
        }
    }
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use larp_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::FrameGeneration => {
            larp_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => larp_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => larp_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::RrScale => larp_gpu::dlss::ask_rr_scale(value),
        Target::RrPreset => larp_gpu::dlss::ask_rr_preset(value.map(|v| v.round() as u32)),
        Target::Sharpening => larp_gpu::sharpen::ask(value.unwrap_or(0.0)),
        Target::Exposure => larp_gpu::planes::ask_exposure(value.unwrap_or(0.0)),
        Target::HudPlacement => larp_gpu::hud_layout::ask_placement(value.unwrap_or(0.0)),
        Target::HudScale => larp_gpu::hud_layout::ask_scale(value.unwrap_or(1.0)),
        Target::FrameGenerator => larp_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => larp_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::VramLimit => larp_gpu::cardmem::ask_percent(value.unwrap_or(0.0).round() as u32),
        Target::TextureBias => larp_gpu::sampler::set_upscaler_bias(value.map_or(-1.0, |v| v as f32)),
        Target::HdrTonemap { field } => larp_gpu::tonemap::ask(field, value),
        Target::NvapiCvv => larp_gpu::nvapi::ask(value.is_some_and(|v| v >= 0.5)),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        Target::Language => {
            const LANG_TAGS: [&str; 10] =
                ["en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru"];
            let tag = match value {
                Some(v) if v >= 0.0 => LANG_TAGS.get(v as usize).copied(),
                _ => None,
            };
            larp_core::i18n::set_language(tag);
        }
        Target::Field { .. } | Target::OutputSize { .. } => {}
    }
}

fn display_choice(target: Target, text: &str) -> String {
    if target == Target::Language {
        let trimmed = text.trim();
        if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
            return larp_core::i18n::text("menu.choice.auto").to_owned();
        }
        return larp_core::i18n::language_name(text).unwrap_or(text).to_owned();
    }
    let key = match text {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "low" => Some("menu.choice.low"),
        "medium" => Some("menu.choice.medium"),
        "high" => Some("menu.choice.high"),
        "ultra" => Some("menu.choice.ultra"),
        "native" => Some("menu.choice.native"),
        "ultra quality" => Some("menu.choice.ultra_quality"),
        "quality" => Some("menu.choice.quality"),
        "balanced" => Some("menu.choice.balanced"),
        "performance" => Some("menu.choice.performance"),
        "ultra performance" => Some("menu.choice.ultra_performance"),
        "boost" => Some("menu.choice.boost"),
        "full" => Some("menu.choice.full"),
        "1 level down" => Some("menu.choice.1_level_down"),
        "2 levels down" => Some("menu.choice.2_levels_down"),
        "auto" => Some("menu.choice.auto"),
        _ => None,
    };
    key.map_or_else(
        || larp_ingame_ui::i18n::tr(text).to_owned(),
        |k| larp_core::i18n::text(k).to_owned(),
    )
}

/// How one of the layer's own options stands, where it can say: a line
/// for the menu, empty with nothing to say.
fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => larp_gpu::reflex::status(),
        Target::FrameGeneration => larp_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => larp_gpu::dlss::status(),
        Target::Sharpening => larp_gpu::sharpen::status(),
        Target::Exposure => larp_gpu::planes::exposure_status(),
        Target::HudPlacement | Target::HudScale => String::new(),
        Target::FrameGenerator => larp_gpu::dlssfg::status(),
        Target::TextureDetail => larp_gpu::cardmem::texture_drop_status(),
        Target::NvapiCvv => larp_gpu::nvapi::status(),
        Target::HdrTonemap { .. } => larp_gpu::tonemap::status(),
        Target::RrScale | Target::RrPreset | Target::VramLimit | Target::TextureBias | Target::Language | Target::FirstPerson | Target::Field { .. } | Target::OutputSize { .. } => String::new(),
    }
}

pub use extra::{set_by_menu, shader_heap_is};

/// A row the layer takes at its next start, outside the settings file.
pub struct StartRow {
    pub key: &'static str,
    /// Kept in the menu's own file (else in `controls.ini`).
    pub menu_file: bool,
    pub values: Vec<&'static str>,
    /// The variable or command-line option that goes first.
    pub first: Option<&'static str>,
    pub variable: Option<&'static str>,
    pub default: Option<&'static str>,
    pub live: bool,
    pub kept: bool,
}

/// Every start option of the menu, in its order.
pub fn start_rows() -> Vec<StartRow> {
    extra::STARTS
        .iter()
        .map(|s| StartRow {
            key: s.key,
            menu_file: s.store == extra::Store::Menu,
            values: s.values.iter().map(|v| v.0).collect(),
            first: s.first,
            variable: extra::variable(s),
            default: extra::wire_default(s),
            live: extra::live(s),
            kept: extra::kept(s),
        })
        .collect()
}

/// The menu tab (a message key) that places a settings-file option, or a
/// start option named `+key`; `None` where the layout does not name it.
pub fn layout_tab(key: &str) -> Option<&'static str> {
    look::layout_tab(key)
}

/// The menu tab of an untested settings-file option.
pub fn untested_tab(key: &str) -> &'static str {
    look::untested_tab_name(key)
}

/// The menu tab whose "Other" section holds tested options the layout does
/// not name.
pub const OTHER_TAB: &str = look::OTHER_TAB;

/// The menu's own file beside the settings file (`menu::menu_file`).
const OVERLAY_STYLE: &str = "overlay_style";

fn parse_overlay_style(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "quick" | "default" => Some(false),
        "classic" => Some(true),
        _ => None,
    }
}

fn saved_classic(file: &file::File) -> bool {
    file.entries()
        .filter(|e| e.key.eq_ignore_ascii_case(OVERLAY_STYLE))
        .filter_map(|e| parse_overlay_style(e.value))
        .last()
        .unwrap_or(false)
}

fn overlay_style_classic(s: &State) -> bool {
    saved_classic(&s.file)
}

fn write_overlay_style(s: &mut State, classic: bool) -> std::io::Result<()> {
    ingame::set_style(ingame::classic_style(ingame::legacy_forced(), classic));
    s.file.set(OVERLAY_STYLE, if classic { "classic" } else { "quick" }, Page::Picture);
    save(&s.path, &s.file.text())
}

fn set_overlay_style(s: &mut State, classic: bool, open_quick: bool) {
    match write_overlay_style(s, classic) {
        Ok(()) => println!("settings       menu: overlay_style -> {}", if classic { "classic" } else { "quick" }),
        Err(e) => println!("settings       menu: {} not written ({e})", s.path.display()),
    }
    s.menu.open_quick = !classic && open_quick;
}

fn menu_path(settings: &Path) -> PathBuf {
    settings.with_file_name("menu_style.ini")
}

/// The menu's own file as key and value.
fn menu_values(settings: &Path) -> std::collections::BTreeMap<String, String> {
    let text = std::fs::read_to_string(menu_path(settings)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect()
}

/// A value of the menu's own file beside `settings`.
pub fn menu_value(settings: &Path, key: &str) -> Option<String> {
    menu_values(settings).remove(key)
}

/// The settings file's keys that are the layer's own and no option of the
/// menu: `larp run` reads them before the title starts ([`layer_value`]).
pub const LAYER_KEYS: &[&str] = &["pipeline_cache_dir", "keep_graphics_pipelines"];

/// The value of one of the layer's own keys ([`LAYER_KEYS`]) in the
/// settings file at `settings`, as written (its last line); none without
/// the file or the key.
pub fn layer_value(settings: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(settings).ok()?;
    layer_value_in(&text, key)
}

fn layer_value_in(text: &str, key: &str) -> Option<String> {
    let file = file::File::parse(text);
    let mut value = None;
    for e in file.entries() {
        if e.key == key {
            value = Some(e.value.to_owned());
        }
    }
    value
}

#[cfg(test)]
mod layer_tests {
    use super::{LAYER_KEYS, SETTINGS, file, layer_value_in};

    #[test]
    fn a_layer_key_is_read_as_written_whatever_its_section() {
        let text = "[picture]\nresolution = default\n\n[layer]\npipeline_cache_dir = D:\\larp cache\\pipelines ; mine\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some(r"D:\larp cache\pipelines"));
    }

    #[test]
    fn the_last_line_of_a_layer_key_counts_and_a_missing_key_is_none() {
        let text = "pipeline_cache_dir = D:\\a\npipeline_cache_dir = default\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some("default"));
        assert_eq!(layer_value_in("[picture]\n", "pipeline_cache_dir"), None);
    }

    #[test]
    fn layer_keys_are_no_menu_options_and_the_default_file_has_each() {
        let text = file::default_text();
        for key in LAYER_KEYS {
            assert!(SETTINGS.iter().all(|s| s.key != *key), "{key} is also an option");
            assert_eq!(layer_value_in(&text, key).as_deref(), Some("default"), "{key}");
        }
    }
}

/// The console chosen in the settings menu for the next start: true for
/// Series S, false for Series X, none if not chosen.
pub fn chosen_console(settings: &Path) -> Option<bool> {
    match menu_value(settings, "console")?.as_str() {
        "series-s" => Some(true),
        "series-x" => Some(false),
        _ => None,
    }
}

static CONSOLE_FROM_COMMAND_LINE: AtomicBool = AtomicBool::new(false);

/// Whether the command line chose the console (the menu's choice is then
/// not used).
pub fn console_from_command_line(given: bool) {
    CONSOLE_FROM_COMMAND_LINE.store(given, Ordering::Relaxed);
}

/// Writes the file's text, through a new file put in its place.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
/// Returns the explicitly requested output resolution `(width, height)` from
/// `LARP_RESOLUTION` or `settings.ini`, or `None` when left at default.
pub fn requested_resolution() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    for o in &s.opts {
        if matches!(o.def.target, Target::OutputSize { .. }) {
            let val = o
                .env
                .as_ref()
                .map(|(_, v)| *v)
                .or_else(|| o.running.map(|i| o.def.choices[i].value));
            if let Some(v) = val {
                return Some(size_of(v));
            }
        }
    }
    None
}

pub fn load(path: PathBuf) {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env(def),
        })
        .collect();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    let mut dof_from_file: Option<bool> = None;
    for e in file.entries() {
        // Read by `larp run` before the title starts.
        if LAYER_KEYS.contains(&e.key) {
            continue;
        }
        if e.key.eq_ignore_ascii_case(OVERLAY_STYLE) {
            if parse_overlay_style(e.value).is_none() {
                tracing::warn!(
                    "settings: {} line {}: `{}` is not a value of overlay_style (quick, classic), ignored",
                    path.display(),
                    e.line,
                    e.value,
                );
            }
            continue;
        }
        if e.key.eq_ignore_ascii_case("depth_of_field") {
            match parse_dof_value(e.value) {
                Some(on) => dof_from_file = Some(on),
                None => tracing::warn!(
                    "settings: {} line {}: `{}` is not a value of depth_of_field (on, off), ignored",
                    path.display(),
                    e.line,
                    e.value,
                ),
            }
            continue;
        }
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    if larp_gpu::tonemap::vignette_off()
        && let Some(vignette) = opts.iter_mut().find(|o| o.def.key == "hdr_vignette")
    {
        vignette.wanted = None;
        vignette.env = None;
    }
    let dof_initial = std::env::var("LARP_DOF")
        .ok()
        .as_deref()
        .and_then(parse_dof_value)
        .or_else(|| menu_value(&path, "depth_of_field").as_deref().and_then(parse_dof_value))
        .or(dof_from_file)
        .unwrap_or(true);
    set_dof_enabled(dof_initial);
    ingame::set_style(ingame::classic_style(ingame::legacy_forced(), saved_classic(&file)));
    if std::env::var_os("LARP_MIXED_INPUT").is_none()
        && let Some(on) = menu_value(&path, "mixed_input").as_deref().and_then(parse_dof_value)
    {
        crate::modules::gameinput::set_mixed_input_enabled(on);
    }
    apply_startup_with(&mut opts, ours);
    if let Some(fps) = opts
        .iter()
        .find(|o| o.def.key == "frame_rate" && o.env.is_none())
        .and_then(Opt::written)
    {
        // A saved cap applies before the first title interval request. Keep it
        // editable in F10 by leaving the environment unset.
        larp_gpu::frame::apply_startup_fps(Some(fps.round() as u32));
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.len(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        if let Some(value) = o.written() {
            let (width, height) = size_of(value);
            larp_gpu::set_present_size(width, height);
        }
        let given = match (&o.env, o.running) {
            (Some((_, v)), _) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            (None, Some(i)) => format!("{} from {}", o.def.choices[i].text, path.display()),
            (None, None) => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    larp_gpu::bug_bundle::set_settings_file(path.clone());
    larp_gpu::bug_bundle::set_save_guard(crate::modules::xgamesave::with_saves_locked);
    *state() = Some(State {
        path,
        file,
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
    });
    larp_gpu::on_alt_enter(alt_enter_switched);
}

/// Alt+Enter switched the window, on the window's thread (`larp_gpu::on_alt_enter`).
fn alt_enter_switched(borderless: bool) {
    if let Some(s) = state().as_mut() {
        extra::alt_enter_switched(s, borderless);
    }
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    LIVE.store(live, Ordering::Relaxed);
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        larp_gpu::on_report(count::report);
    }
}

/// Whether the title's settings manager update condition is hooked (live changes + per-frame hold).
pub fn live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

/// Registers the address of the title's world LOD scale global (`larp_game::hooks::LodScale`).
pub fn lod_scale_at(at: usize) {
    LOD_SCALE_AT.store(at, Ordering::Relaxed);
}

fn lod_default() -> Option<f64> {
    let v = std::env::var("LARP_LOD_SCALE_DEFAULT")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0 && *v <= 8.0)
        .unwrap_or(1.0);
    (v != 1.0).then_some(v)
}

fn lod_want(want: Option<f64>) {
    LOD_WANT.store(want.map_or(0, |v| (v as f32).to_bits()), Ordering::Relaxed);
}

fn lod_hold(want: u32, at: usize) -> Option<u32> {
    if want == 0 || at == 0 {
        return None;
    }
    // SAFETY: mapped title global at `at` (f32 read/written as u32 bits).
    let was = unsafe { (at as *const u32).read_volatile() };
    if was == want {
        return None;
    }
    // SAFETY: same width and alignment as the title's own store.
    unsafe { (at as *mut u32).write_volatile(want) };
    Some(was)
}

fn lod_say(said: &AtomicU8) -> bool {
    let n = said.load(Ordering::Relaxed);
    if n >= 16 {
        return false;
    }
    said.store(n + 1, Ordering::Relaxed);
    true
}

/// Restores the requested `lod_scale` whenever the title overwrites it back to 1.0 (+0x1df504d) or
/// 0.0 (+0x5c7c855). Called every frame from `asking()` (or a fallback thread if not live).
pub fn lod_scale_once() {
    let want = LOD_WANT.load(Ordering::Relaxed);
    let Some(was) = lod_hold(want, LOD_SCALE_AT.load(Ordering::Relaxed)) else {
        return;
    };
    if lod_say(&LOD_SAID) {
        tracing::info!(
            "settings: world lod_scale restored to {} (title overwrote with {})",
            f32::from_bits(want),
            f32::from_bits(was)
        );
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use larp_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
fn kind_width(kind: Kind) -> usize {
    match kind {
        Kind::Bool => 1,
        Kind::U32 | Kind::I32 | Kind::F32 => 4,
    }
}

unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    if block.is_null() || at.checked_add(kind_width(kind)).is_none_or(|end| end > BLOCK_SIZE) {
        return 0.0;
    }
    // SAFETY: inside the block, bounds-checked above.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block, rejecting non-finite numbers and out-of-bounds offsets.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    if block.is_null()
        || !v.is_finite()
        || at.checked_add(kind_width(kind)).is_none_or(|end| end > BLOCK_SIZE)
    {
        return;
    }
    // SAFETY: inside the block, bounds-checked above.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v.clamp(0.0, f64::from(u32::MAX)) as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32),
            Kind::F32 => {
                let f = v as f32;
                if f.is_finite() {
                    p.cast::<f32>().write_unaligned(f);
                }
            }
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::RrScale
            | Target::RrPreset
            | Target::Reflex
            | Target::Upscaler
            | Target::Sharpening
            | Target::HudPlacement
            | Target::HudScale
            | Target::Exposure
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::VramLimit
            | Target::TextureBias
            | Target::HdrTonemap { .. }
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::Language => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
                // When rendering below 4K (e.g. 2560x1440 or 1920x1080 on Series X), enable
                // the title's legacy 4K UI layout flag (+0x638) and size (+0x63C/+0x640) so
                // HUD/menus scale properly and match the patched UI memory pool (Issues #7, #14).
                if (w, h) != (3840, 2160) {
                    write(block, 0x638, Kind::Bool, 1.0);
                    let active = if larp_gpu::hud_layout::virtual_hud() {
                        larp_gpu::hud_layout::active_virtual_size()
                    } else {
                        None
                    };
                    let legacy = legacy_ui_size(active);
                    write(block, 0x63C, Kind::U32, f64::from(legacy.0));
                    write(block, 0x640, Kind::U32, f64::from(legacy.1));
                }
            }
            Target::UpscalerScale
            | Target::RrScale
            | Target::RrPreset
            | Target::Reflex
            | Target::Upscaler
            | Target::Sharpening
            | Target::HudPlacement
            | Target::HudScale
            | Target::Exposure
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::VramLimit
            | Target::TextureBias
            | Target::HdrTonemap { .. }
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::Language => {}
        }
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    // In-game Vibration & Haptics Strength (0..=10 at block+0x230, confirmed at
    // all 11 slider positions in build 1.0.2.1; copied by the title at +0x1d708fe).
    // Observe even when no launcher settings override is active (#17).
    // SAFETY: caller guarantees `block` is BLOCK_SIZE bytes (0x234 <= BLOCK_SIZE).
    let feedback_strength = unsafe { block.add(0x230).cast::<u32>().read_unaligned() };
    crate::modules::gameinput::set_feedback_strength(feedback_strength);
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    let mut ours = Vec::new();
    let mut startup_frame_rate: Option<u32> = None;
    let ext_upscaler = larp_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    for o in &mut s.opts {
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        if first || o.written().is_none() {
            o.title = Some(was);
        }
        let explicit = o.written();
        let mut effective = effective_block_value(o.def.key, explicit, ext_upscaler, keep_taa, o.title);
        if o.def.key == "lod_scale" && effective.is_none() {
            effective = lod_default();
        }
        // Guard rt_local_shadows boot pool: if it booted off (0), hold off for this run.
        if o.def.key == "rt_local_shadows" && !first && rt_local_booted_off() && effective.is_some_and(|v| v > 0.0) {
            effective = Some(0.0);
        }
        if o.def.key == "lod_scale" {
            lod_want(effective);
        }
        if let Some(v) = effective {
            // SAFETY: as above, and writable (the caller).
            unsafe { put(block, o.def.target, v) };
            if first {
                ours.push(format!(
                    "{} {} (the title's {})",
                    o.def.key,
                    o.number(v),
                    o.number(was)
                ));
            }
            if o.def.env == Some("LARP_FRAME_RATE") && o.env.is_some() {
                if first {
                    startup_frame_rate = Some(v.round().max(1.0) as u32);
                }
                if was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (LARP_FRAME_RATE)"
                    );
                }
            }
        }
        if first && o.def.key == "rt_local_shadows" {
            let booted = effective.unwrap_or(was).round().max(0.0) as u32;
            RT_LOCAL_BOOT.store(booted.saturating_add(1), Ordering::Relaxed);
        }
    }
    drop(guard);
    if let Some(fps) = startup_frame_rate {
        larp_gpu::frame::apply_startup_fps(Some(fps));
    }
    if first {
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`larp_game::settings::When::Reset`).
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    lod_scale_once();
    crate::rtultra::frame();
    #[cfg(feature = "diagnostics")]
    count::asked();
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    let mut given = Vec::new();
    let mut live_frame_rate: Option<Option<u32>> = None;
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        if o.def.target.in_block() {
            let explicit = pick.map(|i| o.def.choices[i].value);
            let mut val = effective_block_value(
                o.def.key,
                explicit,
                larp_gpu::dlss::external_active(),
                keep_game_taa(),
                o.title,
            )
            .or(o.title);
            if o.def.key == "rt_local_shadows" && rt_local_booted_off() && val.is_some_and(|v| v > 0.0) {
                val = Some(0.0);
            }
            if o.def.key == "lod_scale" {
                lod_want(explicit.or_else(lod_default));
            }
            if let Some(v) = val {
                // SAFETY: our copy, BLOCK_SIZE bytes.
                unsafe { put(block, o.def.target, v) };
                given.push(format!("{}={}", o.def.key, o.number(v)));
                if o.def.key == "frame_rate" {
                    live_frame_rate = Some(Some(v.round() as u32));
                }
            }
        } else if o.def.key == "frame_rate" {
            live_frame_rate = Some(None);
        }
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    if let Some(fps) = live_frame_rate {
        larp_gpu::frame::apply_live_fps(fps);
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// Resolves the legacy UI surface size (`+0x63C/+0x640`) for sub-4K outputs.
/// Only uses a virtual HUD layout when `ultrawide_output` actually installed one;
/// standard sub-4K Series X/S outputs (`2560x1440`, `1920x1080`, `1664x936`, `1280x720`)
/// use `(3840, 2160)` to match the patched UI memory pool.
fn legacy_ui_size(active_virtual: Option<(u32, u32)>) -> (u32, u32) {
    active_virtual.unwrap_or((3840, 2160))
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use larp_game::settings::{BLOCK_SIZE, SETTINGS, Setting, Target, size_of};

    use super::{
        Opt, Pick, State, applying, env, file, get, legacy_ui_size, menu, parse, put, state,
    };

    #[test]
    fn tree_tessellation_requires_an_explicit_opt_in() {
        let def = SETTINGS.iter().find(|s| s.key == "tree_tessellation_enabled").unwrap();
        for (raw, expected) in [(None, 0.0), (Some("default"), 0.0), (Some("off"), 0.0), (Some("on"), 1.0)] {
            let pick = raw.and_then(|text| parse(def, text).unwrap());
            let opt = Opt { def, wanted: pick, running: pick, queued: None, title: Some(1.0), env: None };
            assert_eq!(super::effective_block_value(def.key, opt.written(), false, true, opt.title), Some(expected));
            assert!(matches!(opt.when(true), super::When::Start(_)));
            if pick.is_none() {
                assert_eq!(opt.text(None), "default (off)");
                assert!(opt.display_text(None).contains(&super::display_choice(def.target, "off")));
            }
        }
    }

    #[test]
    fn output_size_parses_exact_and_shorthand_presets() {
        let res = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let parsed_dims = |raw: &str| {
            parse(res, raw)
                .flatten()
                .map(|idx| size_of(res.choices[idx].value))
        };
        assert_eq!(parsed_dims("2560x1440"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1440p"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1080P"), Some((1920, 1080)));
        assert_eq!(parsed_dims("936p"), Some((1664, 936)));
        assert_eq!(parsed_dims("720p"), Some((1280, 720)));
        assert_eq!(parsed_dims("4k"), Some((3840, 2160)));
        assert_eq!(parsed_dims("2160p"), Some((3840, 2160)));
        assert_eq!(parse(res, "default"), Some(None));
        assert_eq!(parse(res, "800x600"), None);
    }

    #[test]
    fn ultrawide_output_size_is_accepted_from_ini_and_env() {
        let ini = file::File::parse("[picture]\nresolution = 5120x2160\n");
        let entry = ini.entries().find(|entry| entry.key == "resolution").unwrap();
        let res = SETTINGS.iter().find(|s| s.key == entry.key).unwrap();
        let pick = parse(res, entry.value).flatten().expect("valid INI resolution");
        assert_eq!(size_of(res.choices[pick].value), (5120, 2160));

        assert_eq!(res.env, Some("LARP_RESOLUTION"));
        assert_eq!(super::env_value(res, "5120x2160").map(size_of), Some((5120, 2160)));
    }

    #[test]
    fn legacy_ui_size_only_uses_active_virtual_hud() {
        assert_eq!(legacy_ui_size(None), (3840, 2160));
        assert_eq!(legacy_ui_size(Some((5160, 2160))), (5160, 2160));
    }

    /// The title's first [`applying`] of a block holding its own `taa`:
    /// with `taa` at default the block keeps the title's value (nothing of
    /// ours goes in); an explicit 0, 1 or 2 is written over it. Either way
    /// the title's value is read first. The only test of this module that
    /// sets [`super::STATE`].
    #[test]
    fn taa_at_default_leaves_the_titles_value_untouched() {
        let taa = SETTINGS
            .iter()
            .find(|s| s.key == "taa")
            .expect("setting exists");
        let values: Vec<f64> = taa.choices.iter().map(|c| c.value).collect();
        assert_eq!(values, [0.0, 1.0, 2.0]);
        // Non-zero title value (`1` or `2` depending on profile).
        const TITLE: f64 = 2.0;
        // With `taa` at `pick`: the block's `taa` after the apply, and the
        // title's value as read.
        let apply = |pick: Pick| {
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: vec![Opt {
                    def: taa,
                    wanted: pick,
                    running: pick,
                    queued: None,
                    title: None,
                    env: None,
                }],
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let block = copy.as_mut_ptr().cast::<u8>();
            // SAFETY: our copy, BLOCK_SIZE bytes, on this thread only.
            let after = unsafe {
                put(block, taa.target, TITLE);
                applying(block);
                get(block, taa.target)
            };
            let title = state().take().and_then(|s| s.opts[0].title);
            (after, title)
        };
        assert_eq!(apply(None), (Some(TITLE), Some(TITLE)));
        for (i, c) in taa.choices.iter().enumerate() {
            assert_eq!(apply(Some(i)), (Some(c.value), Some(TITLE)), "taa {}", c.text);
        }
    }

    /// `upscaler_mode` read from a variable of its own, so no other test
    /// or the user's environment can race it.
    fn scale_from_env(value: &str) -> Option<(String, f64)> {
        const VAR: &str = "LARP_TEST_663_UPSCALER_SCALE";
        let def = SETTINGS
            .iter()
            .find(|s| s.target == Target::UpscalerScale)
            .unwrap();
        let s = Setting {
            env: Some(VAR),
            ..*def
        };
        // SAFETY: only this test reads or writes this variable.
        unsafe { std::env::set_var(VAR, value) };
        let got = env(&s);
        // SAFETY: as above.
        unsafe { std::env::remove_var(VAR) };
        got
    }

    #[test]
    fn upscaler_scale_env_takes_the_choice_names() {
        assert_eq!(
            scale_from_env("quality"),
            Some(("quality".to_owned(), 2.0 / 3.0))
        );
        assert_eq!(
            scale_from_env(" Ultra Performance "),
            Some(("Ultra Performance".to_owned(), 1.0 / 3.0))
        );
        assert_eq!(scale_from_env("NATIVE"), Some(("NATIVE".to_owned(), 1.0)));
        // A number still works, in range only.
        assert_eq!(scale_from_env("0.75"), Some(("0.75".to_owned(), 0.75)));
        assert_eq!(scale_from_env("0.2"), None);
        assert_eq!(scale_from_env("junk"), None);
    }

    #[test]
    fn keep_game_taa_defaults_on_and_honors_bypass() {
        use super::parse_keep_game_taa;
        assert!(parse_keep_game_taa(None, None));
        assert!(parse_keep_game_taa(Some("0"), Some("1")));
        assert!(!parse_keep_game_taa(Some("1"), None));
        assert!(!parse_keep_game_taa(None, Some("0")));
        assert!(!parse_keep_game_taa(None, Some("off")));
    }

    #[test]
    fn ultra_safety_clamps_hold_broken_tiers_and_honor_opt_outs() {
        use super::clamp_ultra_setting;
        // rt_directional_shadows still held at Low (0.0) by default
        assert_eq!(clamp_ultra_setting("rt_directional_shadows", Some(3.0), Some(0.0), false, false, false, false, false, false, false), Some(0.0));
        assert_eq!(clamp_ultra_setting("rt_directional_shadows", Some(3.0), Some(0.0), true, false, false, false, false, false, false), Some(3.0));
        // #96: shadow_soft_shadows and directional_shadow_quality pass through by default
        assert_eq!(clamp_ultra_setting("shadow_soft_shadows", None, Some(2.0), false, false, false, false, false, false, false), None);
        assert_eq!(clamp_ultra_setting("shadow_soft_shadows", Some(3.0), Some(2.0), false, false, false, false, false, false, false), Some(3.0));
        assert_eq!(clamp_ultra_setting("directional_shadow_quality", None, Some(2.0), false, false, false, false, false, false, false), None);
        assert_eq!(clamp_ultra_setting("directional_shadow_quality", Some(3.0), Some(2.0), false, false, false, false, false, false, false), Some(3.0));
        // #96: opt-in clamps still hold shadow_soft_shadows at Low (0.0) and directional_shadow_quality at Medium (1.0)
        assert_eq!(clamp_ultra_setting("shadow_soft_shadows", None, Some(2.0), false, false, true, false, false, false, false), Some(0.0));
        assert_eq!(clamp_ultra_setting("shadow_soft_shadows", Some(3.0), Some(0.0), false, false, true, false, false, false, false), Some(0.0));
        assert_eq!(clamp_ultra_setting("directional_shadow_quality", None, Some(2.0), false, true, false, false, false, false, false), Some(1.0));
        assert_eq!(clamp_ultra_setting("directional_shadow_quality", Some(3.0), Some(1.0), false, true, false, false, false, false, false), Some(1.0));
        // tree_quality, imposter_quality, alpha_transmission, rt_local_shadows held at retail title value
        assert_eq!(clamp_ultra_setting("tree_quality", Some(3.0), Some(1.0), false, false, false, false, false, false, false), Some(1.0));
        assert_eq!(clamp_ultra_setting("imposter_quality", Some(3.0), Some(1.0), false, false, false, false, false, false, false), Some(1.0));
        assert_eq!(clamp_ultra_setting("alpha_transmission", Some(3.0), Some(2.0), false, false, false, false, false, false, false), Some(2.0));
        assert_eq!(clamp_ultra_setting("rt_local_shadows", Some(3.0), Some(0.0), false, false, false, false, false, false, false), Some(0.0));
        // Opt-outs release each clamp
        assert_eq!(clamp_ultra_setting("tree_quality", Some(3.0), Some(1.0), false, false, false, true, false, false, false), Some(3.0));
        assert_eq!(clamp_ultra_setting("alpha_transmission", Some(3.0), Some(2.0), false, false, false, false, true, false, false), Some(3.0));
        assert_eq!(clamp_ultra_setting("rt_local_shadows", Some(3.0), Some(0.0), false, false, false, false, false, true, false), Some(3.0));
    }

    #[test]
    fn shadow_clamp_env_helpers_default_pass_through_and_honor_opt_ins() {
        use super::{soft_shadows_clamped, sun_shadows_clamped};
        assert!(!soft_shadows_clamped(None, None));
        assert!(!soft_shadows_clamped(Some("0"), Some("1")));
        assert!(soft_shadows_clamped(Some("1"), None));
        assert!(soft_shadows_clamped(Some(" true "), None));
        // Backward-compat: explicit LARP_SOFT_SHADOWS_ABOVE_LOW=0 still engages clamp.
        assert!(soft_shadows_clamped(None, Some("0")));
        assert!(soft_shadows_clamped(None, Some(" off ")));

        assert!(!sun_shadows_clamped(None, None));
        assert!(!sun_shadows_clamped(Some("0"), Some("1")));
        assert!(sun_shadows_clamped(Some("1"), None));
        assert!(sun_shadows_clamped(Some("on"), None));
        // Backward-compat: explicit LARP_SUN_SHADOWS_ABOVE_MEDIUM=0 still engages clamp.
        assert!(sun_shadows_clamped(None, Some("0")));
        assert!(sun_shadows_clamped(None, Some("false")));
    }

    #[test]
    fn gi_ultra_stays_clamped_at_high_even_when_q3_ready_unless_opted_in() {
        use super::{clamp_gi_ultra, clamp_ultra_setting, gi_ultra_allowed};
        assert!(!gi_ultra_allowed(None));
        assert!(!gi_ultra_allowed(Some("0")));
        assert!(!gi_ultra_allowed(Some("false")));
        assert!(gi_ultra_allowed(Some("1")));
        assert!(gi_ultra_allowed(Some(" 1 ")));
        // Default holds Ultra GI at High (2.0) even when rtultra::q3_ready() is true.
        assert_eq!(clamp_gi_ultra(Some(3.0), Some(2.0), false, true), Some(2.0));
        assert_eq!(clamp_gi_ultra(None, Some(3.0), false, true), Some(2.0));
        assert_eq!(clamp_gi_ultra(Some(2.0), Some(2.0), false, true), Some(2.0));
        assert_eq!(clamp_ultra_setting("global_illumination_quality", Some(3.0), Some(2.0), false, false, false, false, false, false, false), Some(2.0));
        // Explicit LARP_RT_GI_ULTRA=1 opt-in permits Ultra GI.
        assert_eq!(clamp_gi_ultra(Some(3.0), Some(2.0), true, true), Some(3.0));
        assert_eq!(clamp_gi_ultra(Some(3.0), Some(2.0), true, false), Some(3.0));
        assert_eq!(clamp_ultra_setting("global_illumination_quality", Some(3.0), Some(2.0), false, false, false, false, false, false, true), Some(3.0));
    }

    #[test]
    fn tessellation_options_require_restart_and_block_writes_reject_non_finite_values() {
        use larp_game::settings::{Kind, When};
        for key in ["tessellation", "tree_tessellation_enabled", "water_tessellation_quality"] {
            let def = SETTINGS.iter().find(|s| s.key == key).expect("tessellation option exists");
            let opt = Opt { def, wanted: Some(0), running: None, queued: None, title: None, env: None };
            assert!(matches!(opt.when(true), When::Start(_)), "{key} must defer to restart");
            assert_eq!(parse(def, "NaN"), None);
            assert_eq!(parse(def, "inf"), None);
            assert_eq!(parse(def, "-inf"), None);
            assert_eq!(parse(def, "0\0"), None);
        }
        let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = copy.as_mut_ptr().cast::<u8>();
        unsafe {
            super::write(block, 0x4d0, Kind::I32, 2.0);
            super::write(block, 0x4d0, Kind::I32, f64::NAN);
            super::write(block, 0x4d0, Kind::I32, f64::INFINITY);
            assert_eq!(super::read(block, 0x4d0, Kind::I32), 2.0);
            super::write(block, BLOCK_SIZE, Kind::F32, 1.0);
            assert_eq!(super::read(block, BLOCK_SIZE, Kind::F32), 0.0);
        }
    }

    #[test]
    fn depth_of_field_parsing_and_change_hook() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use super::{dof_enabled, parse_dof_value, set_dof_change_hook, set_dof_enabled};

        assert_eq!(parse_dof_value("on"), Some(true));
        assert_eq!(parse_dof_value("1"), Some(true));
        assert_eq!(parse_dof_value("default"), Some(true));
        assert_eq!(parse_dof_value("off"), Some(false));
        assert_eq!(parse_dof_value("0"), Some(false));
        assert_eq!(parse_dof_value(" false "), Some(false));
        assert_eq!(parse_dof_value("blurry"), None);

        static SEEN_CALLS: AtomicUsize = AtomicUsize::new(0);
        static LAST_STATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        fn hook(on: bool) {
            SEEN_CALLS.fetch_add(1, Ordering::Relaxed);
            LAST_STATE.store(on, Ordering::Relaxed);
        }

        let prev = dof_enabled();
        set_dof_enabled(true);
        set_dof_change_hook(hook);
        let calls_after_reg = SEEN_CALLS.load(Ordering::Relaxed);
        assert!(calls_after_reg >= 1);
        assert!(LAST_STATE.load(Ordering::Relaxed));

        set_dof_enabled(false);
        assert!(!dof_enabled());
        assert!(!LAST_STATE.load(Ordering::Relaxed));
        assert_eq!(SEEN_CALLS.load(Ordering::Relaxed), calls_after_reg + 1);

        set_dof_enabled(prev);
    }

    #[test]
    fn bvh_quality_parses_ultra_plus_and_lod_hold_restores_clobbered_value() {
        use super::{lod_hold, parse};
        let bvh = SETTINGS.iter().find(|s| s.key == "bvh_quality").unwrap();
        assert_eq!(parse(bvh, "ultra+"), Some(Some(4)));
        assert_eq!(parse(bvh, "ultra_plus"), Some(Some(4)));
        assert_eq!(bvh.choices[4].value, 4.0);

        let mut global: u32 = 1.0f32.to_bits();
        let addr = std::ptr::addr_of_mut!(global) as usize;
        let want = 2.5f32.to_bits();
        assert_eq!(lod_hold(want, addr), Some(1.0f32.to_bits()));
        assert_eq!(f32::from_bits(global), 2.5);
        // No rewrite when already equal
        assert_eq!(lod_hold(want, addr), None);
        // Clobbered to 0.0 -> restored immediately
        global = 0.0f32.to_bits();
        assert_eq!(lod_hold(want, addr), Some(0.0f32.to_bits()));
        assert_eq!(f32::from_bits(global), 2.5);
    }

    #[test]
    fn skodar_frame_generator_applies_before_upscaler_and_texture_bias() {
        use super::{Opt, apply_startup_with, file, ours, parse};
        use larp_game::settings::When;

        let parsed = file::File::parse("[picture]\nupscaler = dlss\ntexture_bias = auto\nframe_generator = skodar\n");
        let mut opts: Vec<Opt> = SETTINGS
            .iter()
            .map(|def| Opt { def, wanted: None, running: None, queued: None, title: None, env: None })
            .collect();
        for e in parsed.entries() {
            let o = opts.iter_mut().find(|o| o.def.key == e.key).expect("known key");
            o.wanted = parse(o.def, e.value).expect("valid value");
        }

        let mut seen = Vec::new();
        let mut skodar_before_upscaler = None;
        let mut skodar_before_texture_bias = None;
        apply_startup_with(&mut opts, |target, value| {
            seen.push((target, value));
            if target == Target::Upscaler {
                skodar_before_upscaler = Some(larp_gpu::dlssfg::skodar_asked());
            }
            if target == Target::TextureBias {
                skodar_before_texture_bias = Some(larp_gpu::dlssfg::skodar_asked());
            }
            if matches!(
                target,
                Target::FrameGenerator | Target::Upscaler | Target::UpscalerScale | Target::TextureBias
            ) {
                ours(target, value);
            }
        });

        let pos = |t: Target| seen.iter().position(|(x, _)| *x == t).expect("target applied");
        assert!(pos(Target::FrameGenerator) < pos(Target::Upscaler));
        assert!(pos(Target::FrameGenerator) < pos(Target::UpscalerScale));
        assert!(pos(Target::FrameGenerator) < pos(Target::TextureBias));
        assert!(pos(Target::NvapiCvv) < pos(Target::Upscaler));
        assert_eq!(skodar_before_upscaler, Some(true));
        assert_eq!(skodar_before_texture_bias, Some(true));
        assert!(larp_gpu::dlssfg::skodar_asked());

        // Restore global generator state so sibling tests are unaffected.
        larp_gpu::dlssfg::ask_generator(None);
        larp_gpu::dlss::ask_upscaler(None);
        larp_gpu::sampler::set_upscaler_bias(-1.0);

        // Verify F10 metadata: switching to or from skodar reports When::Start,
        // while switching between live generators stays When::Now.
        let fg_def = SETTINGS.iter().find(|s| s.key == "frame_generator").unwrap();
        let dlss = parse(fg_def, "dlss").unwrap();
        let fsr = parse(fg_def, "fsr").unwrap();
        let skodar = parse(fg_def, "skodar").unwrap();
        let mut opt = Opt { def: fg_def, wanted: dlss, running: dlss, queued: None, title: None, env: None };
        assert_eq!(opt.when(true), When::Now);
        opt.wanted = fsr;
        assert_eq!(opt.when(true), When::Now);
        opt.wanted = skodar;
        assert!(matches!(opt.when(true), When::Start(_)));
        opt.running = skodar;
        opt.wanted = dlss;
        assert!(matches!(opt.when(true), When::Start(_)));
    }

    #[test]
    fn every_choice_reaches_its_readers() {
        let mut no_variable = Vec::new();
        for s in SETTINGS {
            for (i, c) in s.choices.iter().enumerate() {
                assert_eq!(parse(s, c.text), Some(Some(i)), "{} {}", s.key, c.text);
            }
            if s.env.is_some() && !super::env_takes_every_choice(s) {
                no_variable.push(s.key);
            }
        }
        assert_eq!(no_variable, ["hdr_gamma_correction", "hdr_hue_processor", "hdr_per_channel", "hdr_renodx_upgrade"]);
        let restarting: Vec<&str> = SETTINGS.iter().filter(|s| super::restarts_title(s)).map(|s| s.key).collect();
        assert_eq!(restarting.len(), 4, "{restarting:?}");
        assert!(restarting.contains(&"frame_generator"));
        let unlocked: Vec<&str> = SETTINGS.iter().filter(|s| s.env.is_some() && !super::env_locks(s)).map(|s| s.key).collect();
        assert!(unlocked.contains(&"texture_bias") && unlocked.contains(&"hdr_tonemap") && !unlocked.contains(&"frame_rate"));
    }

    #[test]
    fn start_rows_reach_their_readers() {
        use crate::modules::gameinput::mouse::{AutoCenterMode, ControlsMode};
        let rows = super::start_rows();
        let row = |k: &str| rows.iter().find(|r| r.key == k).unwrap_or_else(|| panic!("{k}"));
        assert_eq!(row("panel_scale").default, Some("100"));
        assert_eq!(row("controls").default, Some("auto"));
        assert_eq!([row("stream_budget").default, row("mixed_input").default, row("panel_shown").default], [None; 3]);
        assert_eq!(row("depth_of_field").variable, Some("LARP_DOF"));
        assert_eq!(row("mixed_input").variable, Some("LARP_MIXED_INPUT"));
        assert_eq!(row("stream_budget").variable, None);
        assert!(["mixed_input", "depth_of_field", "panel_scale", "sensitivity", "display_mode"].iter().all(|k| row(k).live));
        assert!(["advisor", "fg_backend", "controls", "stream_budget"].iter().all(|k| !row(k).live));
        assert!(!row("panel_shown").kept && !row("graphics_preset").kept && row("panel_scale").kept);
        for r in &rows {
            assert!(r.default.is_none_or(|d| r.values.contains(&d)), "{}", r.key);
        }
        for v in &row("depth_of_field").values {
            assert_eq!(super::parse_dof_value(v), Some(*v == "on"));
        }
        for v in &row("mixed_input").values {
            assert_eq!(super::parse_dof_value(v), Some(*v == "on"));
            for mode in [ControlsMode::Pad, ControlsMode::Mnk] {
                assert_eq!(crate::modules::gameinput::parse_mixed_input_env(Some(v), mode), *v == "on");
            }
        }
        for v in &row("vehicle_auto_center").values {
            assert_eq!(AutoCenterMode::parse(v).map(AutoCenterMode::ini_value), Some(*v));
        }
        for v in &row("sensitivity").values {
            assert!(v.parse::<f32>().is_ok_and(|n| n > 0.05), "{v}");
        }
        for key in ["invert_y", "wheel_invert"] {
            assert_eq!(row(key).values, ["0", "1"]);
        }
    }

    #[test]
    fn texture_bias_explicit_env_seeds_startup_and_stays_f10_editable() {
        use super::{Opt, apply_startup_with, env_value, parse};

        let def = SETTINGS.iter().find(|s| s.key == "texture_bias").expect("texture_bias exists");
        let zero_pick = parse(def, "0").expect("valid choice");
        let auto_pick = parse(def, "auto").expect("valid choice");
        let half_pick = parse(def, "0.5").expect("valid choice");

        for (label, initial_wanted) in [
            ("unset", None),
            ("saved auto", auto_pick),
            ("saved 0.5", half_pick),
        ] {
            let mut opts = vec![Opt {
                def,
                wanted: initial_wanted,
                running: None,
                queued: None,
                title: None,
                env: env_value(def, "0").map(|v| ("0".to_owned(), v)),
            }];
            let mut applied = Vec::new();
            apply_startup_with(&mut opts, |t, v| applied.push((t, v)));
            assert_eq!(applied, [(Target::TextureBias, Some(0.0))], "{label}");
            assert!(opts[0].env.is_none(), "{label}: must remain unlocked for F10");
            assert_eq!(opts[0].wanted, zero_pick, "{label}: wanted seeded to 0");
            assert_eq!(opts[0].running, zero_pick, "{label}: running seeded to 0");
            assert_eq!(opts[0].written(), Some(0.0), "{label}");
        }

        // Off-grid manual env value (within 0.0..=2.0) passes exact float without quantization
        // and clears stale saved auto while remaining unlocked for F10.
        let mut off_grid = vec![Opt {
            def,
            wanted: auto_pick,
            running: None,
            queued: None,
            title: None,
            env: env_value(def, "0.1").map(|v| ("0.1".to_owned(), v)),
        }];
        let mut applied = Vec::new();
        apply_startup_with(&mut off_grid, |t, v| applied.push((t, v)));
        assert_eq!(applied, [(Target::TextureBias, Some(0.1))]);
        assert!(off_grid[0].env.is_none());
        assert_eq!(off_grid[0].wanted, None);
    }

    #[test]
    fn texture_bias_auto_env_preserves_saved_ini_and_default() {
        use super::{Opt, apply_startup_with, env_value, parse};

        let def = SETTINGS.iter().find(|s| s.key == "texture_bias").expect("texture_bias exists");
        let half_pick = parse(def, "0.5").expect("valid choice");

        let mut saved = vec![Opt {
            def,
            wanted: half_pick,
            running: None,
            queued: None,
            title: None,
            env: env_value(def, "auto").map(|v| ("auto".to_owned(), v)),
        }];
        let mut applied = Vec::new();
        apply_startup_with(&mut saved, |t, v| applied.push((t, v)));
        assert_eq!(applied, [(Target::TextureBias, Some(0.5))]);
        assert!(saved[0].env.is_none());
        assert_eq!(saved[0].wanted, half_pick);
        assert_eq!(saved[0].running, half_pick);

        let mut default_ini = vec![Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env_value(def, "auto").map(|v| ("auto".to_owned(), v)),
        }];
        let mut applied_default = Vec::new();
        apply_startup_with(&mut default_ini, |t, v| applied_default.push((t, v)));
        assert_eq!(applied_default, [(Target::TextureBias, None)]);
        assert!(default_ini[0].env.is_none());
        assert_eq!(default_ini[0].wanted, None);
        assert_eq!(default_ini[0].running, None);
    }

    #[test]
    fn hdr_tonemap_env_seeds_unset_options_while_preserving_saved_ini_and_f10_unlock() {
        use super::{Opt, apply_startup_with, env_value, parse};

        let game_nits = SETTINGS.iter().find(|s| s.key == "hdr_game_nits").expect("hdr_game_nits exists");
        let tonemap = SETTINGS.iter().find(|s| s.key == "hdr_tonemap").expect("hdr_tonemap exists");
        let peak_nits = SETTINGS.iter().find(|s| s.key == "hdr_peak_nits").expect("hdr_peak_nits exists");
        let gamma = SETTINGS.iter().find(|s| s.key == "hdr_gamma_correction").expect("hdr_gamma_correction exists");

        // Unset settings.ini entries seed from LARP_HDR_* env vars and clear o.env.
        let mut opts = vec![
            Opt {
                def: game_nits,
                wanted: None,
                running: None,
                queued: None,
                title: None,
                env: env_value(game_nits, "200").map(|v| ("200".to_owned(), v)),
            },
            Opt {
                def: tonemap,
                wanted: parse(tonemap, "aces").expect("aces choice"),
                running: None,
                queued: None,
                title: None,
                env: env_value(tonemap, "renodrt").map(|v| ("renodrt".to_owned(), v)),
            },
            Opt {
                def: peak_nits,
                wanted: None,
                running: None,
                queued: None,
                title: None,
                env: env_value(peak_nits, "1037").map(|v| ("1037".to_owned(), v)),
            },
            Opt {
                def: gamma,
                wanted: None,
                running: None,
                queued: None,
                title: None,
                env: env_value(gamma, "2.2").map(|v| ("2.2".to_owned(), v)),
            },
        ];
        let mut applied = Vec::new();
        apply_startup_with(&mut opts, |t, v| applied.push((t, v)));

        assert_eq!(
            applied,
            [
                (Target::HdrTonemap { field: 2 }, Some(200.0)),
                (Target::HdrTonemap { field: 0 }, Some(2.0)),
                (Target::HdrTonemap { field: 1 }, Some(1037.0)),
                (Target::HdrTonemap { field: 17 }, Some(1.0)),
            ]
        );
        assert!(opts.iter().all(|o| o.env.is_none()), "all HDR options stay unlocked for F10");
        assert_eq!(opts[0].wanted, parse(game_nits, "200").unwrap());
        assert_eq!(opts[0].running, parse(game_nits, "200").unwrap());
        assert_eq!(opts[1].wanted, parse(tonemap, "aces").unwrap(), "saved F10 tonemap wins over launcher env");
        assert_eq!(opts[2].wanted, None, "off-grid peak nits passes exact startup float without snapping");
        assert_eq!(opts[3].wanted, parse(gamma, "2.2").unwrap(), "gamma 2.2 maps to choice 1.0, not 2.2");
    }
}
