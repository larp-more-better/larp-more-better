#![cfg_attr(not(windows), allow(dead_code))]
use anyhow::{Context, Result, bail, ensure};
use larp_launcher::{
    self as core, discover, frontier, launch, nv_heap, report, steam_shortcut as steam, store,
};
use larp_settings::{Map, legacy, store::Ini};
use larp_ui::{
    hits::{HitMap, Part},
    i18n::{tf, tr},
    motion::Spring,
    primitives::{FramePacket, OutputSpec, Rect, SLOT_MIDDLE, Shape},
    raster::Image,
    text::TextSystem,
    theme::*,
    views::Painter,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
#[cfg(windows)]
mod desktop;
mod legacy_cache;
mod niche;
mod paint;
pub mod smoke;
const NAMES: [&str; 5] = [
    "Low-End PC",
    "Series S (XSS)",
    "Series X (XSX)",
    "PS5 Pro",
    "Cinematic",
];
const TABS: [&str; 5] = [
    "Home",
    "Graphics",
    "Display & HDR",
    "Controls",
    "Help & Tools",
];
const PLAY: u32 = 1;
const NEXT: u32 = 2;
const BROWSE: u32 = 3;
const BACK: u32 = 4;
const DONE: u32 = 5;
const STEAM: u32 = 7;
const REPORT: u32 = 8;
const HEAP: u32 = 9;
const PRESET: u32 = 10;
const NAV: u32 = 20;
const FIX: u32 = 30;
const WHY: u32 = 31;
const SIMPLE: u32 = 32;
const ADV: u32 = 33;
const FIND: u32 = 34;
const UNDO: u32 = 35;
const MOTION: u32 = 36;
const HISTORY: u32 = 37;
const ENV: u32 = 38;
const GAME: u32 = 39;
const SHADERS: u32 = 40;
const PREV: u32 = 41;
const MORE: u32 = 42;
const ACCOUNT: u32 = 43;
const ISSUE: u32 = 44;
const CLEAN: u32 = 47;
const CONFIRM_CLEAN: u32 = 48;
const DEVELOPER: u32 = 49;
const NICHE: u32 = 50;
const OPTIONS_FILE: u32 = 51;
const ENV_FILE: u32 = 52;
const DESKTOP: u32 = 53;
const INCLUDE_SAVE: u32 = 54;
const MFG: usize = 23;
const PREWARM: usize = MFG + 1;
const HEATWAVE: usize = PREWARM + 1;
const OVERLAY: usize = XESS + 1;
const ROW: u32 = 100;
const MEMORY: usize = HEATWAVE + 1;
const PIPELINES: usize = MEMORY + 1;
const HUD: usize = PIPELINES + 1;
const RR: usize = HUD + 1;
const XESS: usize = RR + 1;
const RESTORE: u32 = 500;
const LAST_RESTORE: u32 = RESTORE + 6;
#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Setup(u8),
    Home,
    Graphics,
    Niche,
    Display,
    Controls,
    Tools,
    History,
    Overrides,
    Shader,
}
const PAGES: [Page; 5] = [
    Page::Home,
    Page::Graphics,
    Page::Display,
    Page::Controls,
    Page::Tools,
];
#[derive(Clone, Copy)]
struct Field<'a> {
    title: &'a str,
    key: &'a str,
    choices: &'a str,
    game: bool,
}
const fn field(
    title: &'static str,
    key: &'static str,
    choices: &'static str,
    game: bool,
) -> Field<'static> {
    Field {
        title,
        key,
        choices,
        game,
    }
}
const FIELDS: &[Field<'static>] = &[
    field(
        "Frame generator",
        "frame_generator",
        "default|skodar|dlss|fsr|mvfg|ditto",
        true,
    ),
    field(
        "Frame generation",
        "frame_generation",
        "default|off|2x|3x|4x|5x|6x",
        true,
    ),
    field("Streamline", "streamline", "on|off", false),
    field("Vertical sync", "vsync", "default|off|on", false),
    field("NVIDIA Reflex", "reflex", "default|off|on|boost", true),
    field(
        "Upscaler",
        "upscaler",
        "default|off|dlss|dlss-rr|fsr|dittosr|xess",
        true,
    ),
    field(
        "Upscaling quality",
        "upscaler_mode",
        "default|native|quality|balanced|performance|ultra quality|ultra performance",
        true,
    ),
    field("Frame Warp", "frame_warp", "off|on", false),
    field("Sync interval", "sync_interval", "default|1|2|3|4", true),
    field("Disable tearing", "no_tearing", "default|off|on", false),
    field("DLSS preset", "dlss_preset", "default|j|k|l|m", false),
    field(
        "RT denoiser tuning",
        "rt_ultra",
        "off|auto|crisp|max|raw|rr",
        false,
    ),
    field("16× anisotropic filtering", "aniso_16", "on|off", false),
    field("Weather correction", "weather_fix", "on|off", false),
    field(
        "Resolution",
        "resolution",
        "default|monitor|1280x720|1920x1080|2560x1080|2560x1440|3440x1440|3840x1600|3840x2160|5120x1440|5120x2160",
        false,
    ),
    field(
        "Window mode",
        "display_mode",
        "default|borderless|windowed|fullscreen",
        false,
    ),
    field("Monitor", "monitor", "primary|1|2|3|4|5|6|7|8|9", false),
    field(
        "Frame pacing",
        "launcher_pacing",
        "manual|auto|fixed|uncapped",
        false,
    ),
    field(
        "Frame rate cap",
        "frame_rate",
        "default|30|40|60|120|240|unlimited|custom",
        true,
    ),
    field("High dynamic range", "hdr", "off|on", false),
    field("Paper white", "hdr_paper_white", "150", false),
    field(
        "Button layout",
        "prompts",
        "auto|xbox|playstation|keys",
        false,
    ),
    field("DualSense haptics", "ds_haptics", "auto|off", false),
    field("MFG Unlocker", "mfg_unlocker", "auto|on|off", false),
    field(
        "Shader prewarm",
        "launcher_prewarm_tier",
        "full|essential",
        false,
    ),
    field("Heatwave distortion", "launcher_heatwave", "on|off", false),
    field("Memory mode", "low_memory", "off|on", false),
    field(
        "Pipelines kept in memory",
        "pipeline_hold",
        "all|drawn",
        false,
    ),
    field("HUD / UI resolution", "ui_half", "default|on|off", false),
    field(
        "RR quality",
        "rr_mode",
        "default|native|quality|balanced|performance|ultra performance",
        true,
    ),
    field("XeSS frame generation", "xess_fg", "off|2|3|4", false),
    field("In-game menu style", "overlay_style", "quick|classic", true),
];
fn config(root: &Path, path: &str) -> Result<Map<String>> {
    let p = core::inside(root, Path::new(path))?;
    if !p.try_exists()? {
        return Ok(Map::new());
    }
    let i = Ini::decode(&core::read(&p, 4 << 20)?)?;
    Ok(if path.ends_with("/settings.ini") {
        i.all_values()
    } else {
        i.values("")
    })
}
#[derive(Debug, PartialEq)]
pub enum Action {
    None,
    Play,
    Pick,
    Reveal(PathBuf),
    OpenIni(PathBuf),
    Draft(String),
    DeveloperMode,
    Quit,
}
#[derive(Clone, Copy, Debug)]
pub enum Input {
    Move(f32, f32),
    Down(f32, f32),
    Up(f32, f32),
    Key(u32),
    Char(char),
    Search,
    Pad(u16),
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InputMode {
    Pointer,
    Keyboard,
    Gamepad,
}
#[derive(Debug)]
enum Job {
    Cleaned(u64),
    Steam,
    Report(PathBuf),
    Heap(nv_heap::Record),
}
struct Task {
    worker: std::thread::JoinHandle<Result<Job>>,
    label: &'static str,
    progress: Arc<AtomicUsize>,
}
const CONSENT: u32 = 46;
struct HeapReading {
    dir: PathBuf,
    gpu: String,
    leaf: String,
    target: u32,
    value: Option<u32>,
}
impl HeapReading {
    fn record(self) -> Result<nv_heap::Record> {
        nv_heap::Record::observe(
            &self.dir,
            &self.gpu,
            "unknown",
            &self.leaf,
            Some(self.target),
            self.value,
        )
    }
}
struct Pending {
    before: (Map<String>, Map<String>),
    options: Map<String>,
    game: Map<String>,
    due: Instant,
    message: String,
}
pub struct AppState {
    #[cfg(test)]
    rechecks: usize,
    pending: Option<Pending>,
    banner: Option<String>,
    include_save: bool,
    save_error: Option<&'static str>,
    niche: Vec<niche::Entry>,
    niche_from: (Page, usize, Option<String>),
    list_edit: Option<(usize, String)>,
    heap_status: String,
    close_steam: bool,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    sources: Option<(Option<image::DynamicImage>, Option<image::DynamicImage>)>,
    displayed: larp_ui::primitives::Stamp,
    hover: Option<u32>,
    pointer: Option<(f32, f32)>,
    developer_mode: Option<bool>,
    mode: InputMode,
    persisted: bool,
    root: PathBuf,
    art: PathBuf,
    pub game: Option<PathBuf>,
    release: Option<discover::Release>,
    legacy: legacy::Legacy,
    version: String,
    pub(crate) hw: discover::Hardware,
    options: Map<String>,
    settings_path: String,
    settings: Map<String>,
    env: Map<String>,
    page: Page,
    focus: u32,
    down: Option<(u32, Part)>,
    selected: Option<usize>,
    advanced: bool,
    why: bool,
    offset: usize,
    search: Option<String>,
    custom: Option<String>,
    steam: Vec<(PathBuf, u32)>,
    account: usize,
    installed: bool,
    heap: Option<nv_heap::Record>,
    xess_ready: bool,
    snapshots: Vec<String>,
    undo: Option<String>,
    message: String,
    until: f64,
    changed: Vec<String>,
    flash: f64,
    pub hits: HitMap,
    mask: u32,
    clock: Instant,
    pub packet: FramePacket,
    pub text: Option<TextSystem>,
    seq: u64,
    pub backdrop: Image,
    alternate: Option<Image>,
    pub home_bg: bool,
    pub bg_revision: u64,
    custom_art: bool,
    springs: std::collections::HashMap<u32, Spring>,
    pub animate: bool,
    reduce: bool,
    pub os_reduce: bool,
    task: Option<Task>,
    cleanup: legacy_cache::Cleanup,
    first_steam: bool,
    after: Option<u32>,
    smoke: bool,
    guard: Guard,
    issue: Option<String>,
    probe: Option<std::thread::JoinHandle<Result<HeapReading>>>,
}
#[derive(Default)]
struct Guard {
    edits: Map<String>,
    blocked: Vec<String>,
    notice: Option<&'static str>,
}

#[cfg(not(windows))]
fn developer_mode() -> Option<bool> {
    None
}

#[cfg(windows)]
fn developer_mode() -> Option<bool> {
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::*,
        },
        core::{PCWSTR, w},
    };
    let mut key = HKEY::default();
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    unsafe {
        match RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock"),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        ) {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND => return Some(false),
            _ => return None,
        }
        let status = RegGetValueW(
            key,
            PCWSTR::null(),
            w!("AllowDevelopmentWithoutDevLicense"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut bytes),
        );
        let _ = RegCloseKey(key);
        match status {
            ERROR_FILE_NOT_FOUND => Some(false),
            ERROR_SUCCESS if bytes == 4 && value <= 1 => Some(value == 1),
            _ => None,
        }
    }
}

impl AppState {
    pub fn refresh_developer_mode(&mut self) {
        self.developer_mode = developer_mode();
    }

    fn developer_hint(&self) -> bool {
        let effective = |wire: &str, index: usize| {
            self.env
                .get(wire)
                .map(String::as_str)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| self.value(FIELDS[index]))
                .trim()
                .to_ascii_lowercase()
        };
        self.developer_mode == Some(false)
            && (matches!(
                effective("LARP_FRAME_GENERATION", 1).as_str(),
                "2x" | "3x" | "4x" | "5x" | "6x"
            ) || effective("LARP_XESS_FG", XESS) != "off")
    }

    pub fn open(root: &Path, art: PathBuf, smoke: bool) -> Result<Self> {
        let real_root = legacy_cache::real_directory(root);
        let root = core::resolved_root(root)?;
        #[cfg(windows)]
        let (verified, probe) = match nv_heap::open(&root) {
            Ok((release, probe)) => (Ok(release), probe),
            Err(e) => (Err(e), None),
        };
        #[cfg(not(windows))]
        let verified = discover::verify(&root);
        let (release, banner) = match verified {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(tf("Read only · {0}", &[&format!("{e:#}")]))),
        };
        let version = release
            .as_ref()
            .map(|r| r.version.clone())
            .unwrap_or_default();
        let l = legacy::load()?;
        let libraries = if smoke {
            vec![root.join("fake-steam")]
        } else {
            discover::steam_roots()
        };
        let game = discover::game(&root, &libraries);
        let steam = libraries
            .into_iter()
            .flat_map(|p| {
                steam::accounts(&p)
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |a| (p.clone(), a))
            })
            .collect();
        let hw = discover::hardware();
        let setup = release.is_some()
            && (!root.join("game-dir.txt").is_file()
                || game.is_none()
                || config(&root, "options.ini").is_ok_and(|v| !v.contains_key("launcher_setup")));
        let persisted = game.as_ref().is_some_and(|game| {
            core::read(&root.join("game-dir.txt"), 65536).is_ok_and(|b| {
                let raw = String::from_utf8_lossy(&b);
                let trimmed = raw.trim();
                trimmed == game.to_string_lossy()
                    || game
                        .parent()
                        .is_some_and(|p| trimmed == p.to_string_lossy())
            })
        });
        let mut s = Self {
            #[cfg(test)]
            rechecks: 0,
            pending: None,
            banner,
            include_save: false,
            save_error: None,
            niche: vec![],
            niche_from: (Page::Tools, 0, None),
            list_edit: None,
            heap_status: if hw.vendor == Some(0x10de) {
                "NVIDIA driver profile unavailable for this build"
            } else {
                "Requires a supported NVIDIA graphics card"
            }
            .into(),
            close_steam: false,
            cancel: Arc::default(),
            sources: None,
            displayed: Default::default(),
            hover: None,
            pointer: None,
            developer_mode: developer_mode(),
            mode: InputMode::Pointer,
            persisted,
            root,
            art,
            game,
            release,
            legacy: l,
            version,
            hw,
            options: Map::new(),
            settings_path: String::new(),
            settings: Map::new(),
            env: Map::new(),
            page: if setup { Page::Setup(1) } else { Page::Home },
            focus: if setup { NEXT } else { PLAY },
            down: None,
            selected: None,
            advanced: false,
            why: true,
            offset: 0,
            search: None,
            custom: None,
            steam,
            account: 0,
            installed: false,
            heap: None,
            xess_ready: false,
            snapshots: vec![],
            undo: None,
            message: String::new(),
            until: 0.,
            changed: vec![],
            flash: 0.,
            hits: HitMap::default(),
            mask: 0,
            clock: Instant::now(),
            packet: FramePacket::with_capacity(),
            text: Some(TextSystem::new()),
            seq: 0,
            backdrop: Image::new(0, 0),
            alternate: None,
            home_bg: false,
            bg_revision: 0,
            custom_art: false,
            springs: Default::default(),
            animate: false,
            reduce: false,
            os_reduce: false,
            task: None,
            cleanup: Default::default(),
            first_steam: false,
            after: None,
            smoke,
            guard: Guard::default(),
            issue: None,
            probe: None,
        };
        if let Err(e) = s.reload() {
            s.banner = Some(tf("Settings unavailable · {0}", &[&format!("{e:#}")]));
            s.goto(Page::Home);
        }
        s.reduce = s.options.get("launcher_reduce").is_some_and(|v| v == "on");
        if real_root
            && s.writable()
            && !smoke
            && let Some(r) = &s.release
        {
            s.cleanup.scan(s.root.clone(), r);
        }
        s.check_steam();
        #[cfg(windows)]
        if !smoke
            && let Some(r) = &s.release
            && r.legacy
            && s.banner.is_none()
            && let Some(target) = nv_heap::target(s.hw.vendor, s.hw.dedicated_mib)
            && let Some(leaf) = r.exe.file_name().and_then(|n| n.to_str())
        {
            let leaf = leaf.to_owned();
            let gpu = s.hw.gpu.clone().unwrap_or("NVIDIA".into());
            match std::thread::Builder::new().spawn(move || {
                let dir = nv_heap::profile_dir().context("Cannot access NVIDIA profile folder")?;
                let v = probe.context("NVIDIA profile unavailable")?.query()?;
                Ok(HeapReading {
                    dir,
                    gpu,
                    leaf,
                    target,
                    value: v,
                })
            }) {
                Ok(p) => s.probe = Some(p),
                Err(e) => {
                    s.heap_status = tf("Cannot start NVIDIA profile check · {0}", &[&e.to_string()])
                }
            }
        }
        Ok(s)
    }
    pub fn log(&self, message: &str) {
        launch::launcher_log(&self.root, message);
    }
    pub fn refresh_display(&mut self, hw: discover::Hardware) -> Result<()> {
        self.hw = hw;
        self.guard = self.guard()?;
        Ok(())
    }
    fn check_steam(&mut self) {
        self.installed = self.steam.get(self.account).is_some_and(|(p, a)| {
            steam::installed(p, *a, &self.root.join("larp-launcher.exe")).unwrap_or(false)
        })
    }
    fn reload(&mut self) -> Result<()> {
        self.options = config(&self.root, "options.ini").context("Cannot read options.ini")?;
        self.settings_path = discover::settings_rel(&discover::title_id(&self.root, None));
        self.settings =
            config(&self.root, &self.settings_path).context("Cannot read settings.ini")?;
        self.env = frontier::env_file(&self.root).context("Cannot read env.ini")?;
        self.xess_ready = frontier::xess_ready(&self.root);
        self.selected = self
            .options
            .get("launcher_preset")
            .and_then(|s| NAMES.iter().position(|n| n == s));
        self.guard = self.guard()?;
        Ok(())
    }
    fn guard(&self) -> Result<Guard> {
        let Some(r) = &self.release else {
            return Ok(Guard::default());
        };
        let (preview, notice) = if r.legacy {
            frontier::preview(
                &self.root,
                &self.legacy,
                &self.options,
                &self.settings,
                &self.env,
                &self.hw,
            )?
        } else {
            (
                launch::signed_preview(&self.root, r, &self.options, &self.settings, &self.env)?.0,
                None,
            )
        };
        let mut guard = Guard {
            blocked: preview.blockers,
            notice,
            ..Default::default()
        };
        for c in preview.changes {
            let v = c
                .after
                .as_ref()
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty() && *v != "default")
                .unwrap_or("");
            guard.edits.insert(c.key, v.into());
        }
        Ok(guard)
    }
    pub fn live(&self) -> bool {
        self.release.is_some()
    }
    fn writable(&self) -> bool {
        self.live() && self.banner.is_none()
    }
    fn presets(&self) -> bool {
        self.writable() && self.release.as_ref().is_some_and(|r| r.legacy)
    }
    fn editable(&self, f: Field) -> bool {
        self.writable()
            && self.release.as_ref().is_some_and(|r| {
                r.legacy
                    || r.catalog.get(f.key).is_ok_and(|def| {
                        (def.owner == "game") == f.game
                            && f.choices
                                .split('|')
                                .filter(|v| *v != "custom")
                                .all(|v| def.domain.accepts(&v.into()))
                    })
            })
    }
    fn check(&mut self) -> Result<()> {
        ensure!(self.writable(), "Read-only build");
        if !self.release.as_ref().unwrap().stamp.unchanged()? {
            #[cfg(test)]
            {
                self.rechecks += 1;
            }
            let r = discover::verify(&self.root)?;
            ensure!(
                self.release.as_ref().is_some_and(|old| old.hash == r.hash
                    && old.version == r.version
                    && old.legacy == r.legacy),
                "Build changed. Reopen the launcher."
            );
            self.release = Some(r);
        }
        Ok(())
    }
    fn stage(&mut self, o: Map<String>, g: Map<String>, msg: &str) -> Result<()> {
        ensure!(self.writable(), "Read only");
        let p = self.pending.get_or_insert_with(|| Pending {
            before: (self.options.clone(), self.settings.clone()),
            options: Map::new(),
            game: Map::new(),
            due: Instant::now(),
            message: String::new(),
        });
        p.due = Instant::now() + std::time::Duration::from_millis(250);
        p.message = msg.into();
        self.options.extend(o.clone());
        for (k, v) in &g {
            if v == "default" {
                self.settings.remove(k);
            } else {
                self.settings.insert(k.clone(), v.clone());
            }
        }
        p.options.extend(o);
        p.game.extend(g);
        self.guard = self.guard()?;
        Ok(())
    }
    pub fn flush(&mut self) -> Result<()> {
        if let Some(p) = self.pending.take() {
            (self.options, self.settings) = p.before;
            if let Err(e) = self.commit(p.options, p.game, &p.message) {
                self.guard = self.guard().unwrap_or_default();
                return Err(e.context("Could not save changes"));
            }
        }
        Ok(())
    }
    fn save(&mut self, o: Map<String>, g: Map<String>, msg: &str) -> Result<()> {
        self.flush()?;
        self.commit(o, g, msg)
    }
    fn commit(&mut self, o: Map<String>, g: Map<String>, msg: &str) -> Result<()> {
        let options = !o.is_empty();
        let result = self.write_changes(o, g, msg);
        self.save_error = result.as_ref().err().map(|error| {
            let reason = format!("{error:#}");
            self.log(&format!("Could not save changes: {reason}"));
            if reason.contains("game already running") {
                "Could not save — close the game first"
            } else if reason.contains("changed") || reason.contains("external edit") {
                "Could not save — settings changed outside the launcher. Reopen the launcher to refresh."
            } else if options {
                "Could not save — check options.ini permissions and logs/launcher.log"
            } else {
                "Could not save — check settings.ini permissions and logs/launcher.log"
            }
        });
        result
    }
    fn write_changes(&mut self, o: Map<String>, g: Map<String>, msg: &str) -> Result<()> {
        self.check()?;
        let mut edits = vec![];
        for (path, patch, old) in [
            ("options.ini", &o, &self.options),
            (self.settings_path.as_str(), &g, &self.settings),
        ] {
            if patch.is_empty() {
                continue;
            }
            if let Some(edit) = store::preview(&self.root, path, |i| {
                let current = if path == self.settings_path {
                    i.all_values()
                } else {
                    i.values("")
                };
                ensure!(
                    current == *old,
                    "Settings changed outside the launcher. Reopen to refresh."
                );
                for (k, v) in patch {
                    if path == self.settings_path {
                        i.set_game(k, if v.is_empty() { "default" } else { v })?
                    } else if v.is_empty() {
                        i.archive("", k)
                    } else {
                        i.set("", k, v)?
                    }
                }
                Ok(())
            })? {
                edits.push(edit)
            }
        }
        let id = store::save(&self.root, &edits)?;
        self.reload()?;
        self.toast(msg.into(), id);
        Ok(())
    }
    fn preset(&mut self, i: usize) -> Result<()> {
        ensure!(self.presets(), "No quality presets for this build");
        let (mut o, mut g) = (Map::new(), Map::new());
        let name = NAMES[i];
        self.legacy.quality[name].patch(&mut o, &mut g);
        if !frontier::needs_rr_default("dlss-rr", &self.settings) {
            g.remove("rr_mode");
        }
        if o.get("resolution").is_some_and(|r| r == "monitor") {
            let explicit = |s: &String| {
                s.split_once('x')
                    .is_some_and(|(w, h)| w.parse::<u32>().is_ok() && h.parse::<u32>().is_ok())
            };
            if self.options.get("resolution").is_some_and(explicit) {
                o.remove("resolution");
            } else if self.settings.get("resolution").is_some_and(explicit)
                && !self
                    .options
                    .get("resolution")
                    .is_some_and(|r| r == "monitor")
            {
                o.insert("resolution".into(), "default".into());
            }
            g.remove("resolution");
        }
        o.insert("launcher_preset".into(), name.into());
        o.insert("launcher_pacing".into(), "manual".into());
        self.save(o, g, &tf("{0} applied", &[tr(name)]))
    }
    fn low_ram(&self) -> bool {
        self.options
            .get("low_memory")
            .is_some_and(|v| v.eq_ignore_ascii_case("on"))
    }
    fn value<'a>(&'a self, f: Field<'a>) -> &'a str {
        if f.key == "low_memory" {
            return if self.low_ram() { "on" } else { "off" };
        }
        if f.key == "launcher_prewarm_tier" && !self.options.contains_key(f.key) && self.low_ram() {
            return "essential";
        }
        (if f.game {
            &self.settings
        } else {
            &self.options
        })
        .get(f.key)
        .map(String::as_str)
        .unwrap_or_else(|| f.choices.split('|').next().unwrap())
    }
    fn different(&self, f: Field) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        let q = &self.legacy.quality[NAMES[index]];
        let baseline = (if f.game { &q.game } else { &q.launcher })
            .get(f.key)
            .map(String::as_str)
            .unwrap_or_else(|| f.choices.split('|').next().unwrap());
        self.value(f) != baseline
    }
    fn update(&mut self, f: Field, v: &str) -> Result<()> {
        let (mut o, mut g) = (Map::new(), Map::new());
        (if f.game { &mut g } else { &mut o }).insert(f.key.to_owned(), v.into());
        if f.key == "upscaler"
            && self.editable(FIELDS[RR])
            && frontier::needs_rr_default(v, &self.settings)
        {
            g.insert("rr_mode".into(), "balanced".into());
        }
        if !self.presets() {
            let def = self
                .release
                .as_ref()
                .context("Read-only")?
                .catalog
                .get(f.key)?;
            ensure!(
                self.editable(f) && def.domain.accepts(&v.into()),
                "Unsupported value"
            );
            return self.stage(o, g, "Setting saved");
        }
        let pacing = self.value(FIELDS[17]);
        if matches!(f.key, "frame_rate" | "launcher_pacing")
            && pacing == "auto"
            && (f.key == "frame_rate" || v != "auto")
        {
            o.insert(
                "vsync".into(),
                self.options
                    .get("launcher_before_auto")
                    .cloned()
                    .unwrap_or_else(|| "default".into()),
            );
        }
        match f.key {
            "resolution" => {
                if v != "monitor" {
                    g.insert("resolution".into(), v.into());
                }
            }
            "display_mode" => {
                g.insert(
                    "borderless".into(),
                    if v == "borderless" {
                        "on"
                    } else if v == "windowed" {
                        "off"
                    } else {
                        "default"
                    }
                    .into(),
                );
            }
            "monitor" => {
                o.insert("launcher_monitor".into(), "on".into());
            }
            "frame_rate" => {
                o.insert("launcher_pacing".into(), "manual".into());
            }
            "launcher_pacing" => {
                if pacing == "manual" && v != "manual" {
                    o.insert("launcher_manual_rate".into(), self.value(FIELDS[18]).into());
                }
                let rate = match v {
                    "auto" => {
                        ensure!(
                            self.hw
                                .refresh
                                .and_then(|h| launch::vrr_rate(h, &self.settings))
                                .is_some(),
                            "No active display refresh detected"
                        );
                        if pacing != "auto" {
                            o.insert("launcher_before_auto".into(), self.value(FIELDS[3]).into());
                        }
                        o.insert("vsync".into(), "off".into());
                        "default"
                    }
                    "fixed" => "60",
                    "uncapped" => "unlimited",
                    _ => self
                        .options
                        .get("launcher_manual_rate")
                        .map(String::as_str)
                        .unwrap_or("default"),
                };
                g.insert("frame_rate".into(), rate.into());
            }
            _ => {}
        }
        self.stage(o, g, &tf("{0} saved", &[tr(f.title)]))
    }
    fn row(&self, i: usize) -> Field<'_> {
        if i < FIELDS.len() {
            FIELDS[i]
        } else {
            self.niche[i - FIELDS.len()].field()
        }
    }
    fn rows(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        match self.page {
            Page::Graphics => {
                if !self.advanced || self.search.is_some() {
                    rows.extend(0..7);
                }
                rows.push(RR);
                if self.advanced || self.search.is_some() {
                    rows.extend([7, XESS]);
                    rows.extend(MFG..RR);
                    rows.extend(8..14);
                }
            }
            Page::Niche => rows.extend(FIELDS.len()..FIELDS.len() + self.niche.len()),
            Page::Display => rows.extend(14..21),
            Page::Controls => {
                rows.extend(21..MFG);
                rows.push(OVERLAY);
            }
            _ => {}
        }
        rows.into_iter()
            .filter(|&i| {
                self.search.as_ref().is_none_or(|q| {
                    let f = self.row(i);
                    format!("{} {} {}", f.title, tr(f.title), f.key)
                        .to_lowercase()
                        .contains(&q.to_lowercase())
                })
            })
            .collect()
    }
    fn reset_focus(&mut self) {
        for i in 920..924 {
            self.springs.remove(&i);
        }
    }
    fn highlighted(&self, id: u32) -> bool {
        id != 0
            && if self.mode == InputMode::Pointer {
                self.hover == Some(id)
            } else {
                self.focus == id
            }
    }
    fn goto(&mut self, page: Page) {
        self.reset_focus();
        self.cleanup.disarm();
        self.page = page;
        self.list_edit = None;
        self.save_error = None;
        self.close_steam = false;
        self.hover = None;
        self.offset = 0;
        self.search = None;
        self.custom = None;
        self.down = None;
        self.mask = 0;
        self.focus = match page {
            Page::Home | Page::Setup(3) => PLAY,
            Page::Setup(1) => NEXT,
            Page::Setup(2) => PRESET + 3,
            Page::Graphics => SIMPLE,
            Page::Niche => FIND,
            Page::Display => ROW + 14,
            Page::Controls => ROW + 21,
            Page::Tools => REPORT,
            _ => BACK,
        };
        self.springs.remove(&900);
        self.until = 0.;
    }
    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }
    pub fn toast(&mut self, m: String, id: Option<String>) {
        self.message = m;
        self.undo = id;
        self.until = self.now() + 5.;
        self.springs.remove(&901);
    }
    pub fn tick(&self) -> bool {
        self.animate || self.polling() || self.until > 0. || self.flash > 0.
    }
    fn start(
        &mut self,
        label: &'static str,
        work: impl FnOnce(Arc<AtomicUsize>) -> Result<Job> + Send + 'static,
    ) -> Result<()> {
        ensure!(self.task.is_none(), "Wait for the current operation");
        let progress = Arc::new(AtomicUsize::new(0));
        let p = progress.clone();
        self.task = Some(Task {
            label,
            progress,
            worker: std::thread::Builder::new().spawn(move || work(p))?,
        });
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Action> {
        self.cleanup.poll();
        if self.probe.as_ref().is_some_and(|p| p.is_finished()) {
            match self
                .probe
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("NVIDIA profile check stopped")))
                .and_then(HeapReading::record)
            {
                Ok(r) => self.heap = Some(r),
                Err(e) => {
                    self.log(&format!("NVIDIA profile check failed: {e:#}"));
                    self.heap_status = tf("Profile check failed · {0}", &[&format!("{e:#}")])
                }
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.due)
        {
            self.flush()?;
        }
        if self.task.as_ref().is_none_or(|t| !t.worker.is_finished()) {
            return Ok(Action::None);
        }
        let worker = self.task.take().unwrap().worker;
        let after = self.after.take();
        let job = worker
            .join()
            .map_err(|_| anyhow::anyhow!("Tool stopped"))
            .and_then(|r| r);
        let job = match job {
            Err(e) if after.is_some() => {
                self.optional_failed(e);
                return Ok(Action::None);
            }
            other => other?,
        };
        match job {
            Job::Cleaned(bytes) => self.toast(
                tf(
                    "Freed {0} from old v0.5 shader cache",
                    &[&legacy_cache::readable(bytes)],
                ),
                None,
            ),
            Job::Steam => {
                self.check_steam();
                self.first_steam = false;
                self.toast("Added to Steam · Start Steam again".into(), None)
            }
            Job::Report(p) => {
                self.toast("Report saved locally".into(), None);
                self.issue = Some(report::issue_url(
                    self.version.split('-').next().unwrap_or(""),
                    0,
                )?);
                return Ok(Action::Reveal(p));
            }
            Job::Heap(r) => {
                self.toast(
                    format!(
                        "{} · {}",
                        tr("NVIDIA shader heap"),
                        tr(&format!("{:?}", r.state))
                    ),
                    None,
                );
                self.heap = Some(r)
            }
        }
        if let Some(id) = after {
            return self.activate(id, 1, None);
        }
        Ok(Action::None)
    }

    fn optional_failed(&mut self, e: anyhow::Error) {
        self.first_steam = false;
        self.close_steam = false;
        self.toast(
            tf(
                "Play now · Retry in Help & Tools · {0}",
                &[&format!("{e:#}")],
            ),
            None,
        );
    }
    pub fn closing(&mut self) {
        self.cleanup.cancel();
        self.cancel.store(true, Ordering::Relaxed);
        self.after = None;
    }
    fn save_game_hint(&mut self, exe: &Path) -> Result<()> {
        self.check()?;
        let hint = exe
            .parent()
            .filter(|dir| discover::resolve_executable(dir).as_deref() == Some(exe))
            .unwrap_or(exe);
        core::atomic(
            &self.root.join("game-dir.txt"),
            hint.to_str().context("Path encoding")?.as_bytes(),
        )?;
        self.persisted = true;
        Ok(())
    }
    pub fn choose(&mut self, target: PathBuf) -> Result<()> {
        let resolved = if target.is_file() {
            let parent = core::resolved_root(target.parent().context("Select target executable")?)?;
            let name = target.file_name().context("Select target executable")?;
            core::inside(&parent, Path::new(name))?
        } else {
            core::resolved_root(&target)?
        };
        let exe = discover::resolve_executable(&resolved).context("Select target executable")?;
        self.save_game_hint(&exe)?;
        self.game = Some(exe);
        self.reload()
    }
    fn activate(&mut self, id: u32, dir: i32, fraction: Option<f32>) -> Result<Action> {
        use Page::*;
        let root = self.root.clone();
        if id != CONFIRM_CLEAN {
            self.cleanup.disarm();
        }
        if !(ROW..RESTORE).contains(&id) {
            self.flush()?;
        }
        match id {
            NAV..=24 => self.goto(PAGES[(id - NAV) as usize]),
            GAME if !self.writable() => bail!("Read only"),
            GAME => self.goto(Setup(1)),
            DEVELOPER if self.developer_hint() => return Ok(Action::DeveloperMode),
            CLEAN | CONFIRM_CLEAN => self.clean_old(id == CONFIRM_CLEAN)?,
            BROWSE => return Ok(Action::Pick),
            NEXT => match self.page {
                Setup(1) => {
                    let Some(game) = self.game.clone() else {
                        return Ok(Action::Pick);
                    };
                    self.save_game_hint(&game)?;
                    self.goto(Setup(if self.presets() { 2 } else { 3 }));
                }
                Setup(2) => {
                    if self.selected.is_none() {
                        self.preset(3)?
                    }
                    self.goto(Setup(3))
                }
                _ => {}
            },
            BACK if self.page == Setup(1) && !self.persisted => return Ok(Action::Quit),
            NICHE if self.presets() && matches!(self.page, Graphics | Tools) => {
                self.niche = niche::entries(&self.legacy.plan)?;
                self.niche_from = (self.page, self.offset, self.search.take());
                self.goto(Niche);
            }
            BACK if self.page == Niche => {
                let (page, offset, search) = self.niche_from.clone();
                self.goto(page);
                self.offset = offset;
                self.search = search;
                self.focus = NICHE;
            }
            OPTIONS_FILE | ENV_FILE if matches!(self.page, Niche | Overrides) => {
                let name = if id == OPTIONS_FILE {
                    "options.ini"
                } else {
                    "env.ini"
                };
                let path = core::inside(&root, Path::new(name))?;
                if !path.try_exists()? {
                    self.check()?;
                    fs::File::create_new(&path)?;
                }
                ensure!(path.is_file(), "{}", tf("Cannot open {0}", &[name]));
                return Ok(Action::OpenIni(path));
            }
            BACK => self.goto(match self.page {
                Setup(3) if !self.presets() => Setup(1),
                Setup(n) if n > 1 => Setup(n - 1),
                History | Overrides => Tools,
                _ => Home,
            }),
            PLAY | DONE => {
                ensure!(!self.busy(), "Wait for the current operation");
                if self.page == Setup(3) && !self.options.contains_key("launcher_setup") {
                    self.save(
                        Map::from([("launcher_setup".into(), "done".into())]),
                        Map::new(),
                        "Setup complete",
                    )?;
                }
                if self.page == Setup(3) && self.first_steam {
                    if let Err(e) = self.tool(STEAM) {
                        self.optional_failed(e)
                    } else {
                        self.after = Some(id);
                    }
                } else if id == DONE {
                    self.goto(Home)
                } else if self.game.is_none() && self.writable() {
                    self.goto(Setup(1))
                } else if let Some(reason) = &self.banner {
                    bail!("{reason}");
                } else {
                    return Ok(Action::Play);
                }
            }
            PRESET..=14 => self.preset((id - PRESET) as usize)?,
            SIMPLE | ADV | 45 => {
                self.reset_focus();
                self.advanced = id != SIMPLE;
                self.search = None;
                self.offset = 0;
                self.springs.remove(&900);
            }
            FIND if matches!(self.page, Setup(_)) => {}
            FIND if self.page == Niche => {
                self.list_edit = None;
                self.search.get_or_insert_with(String::new);
                self.focus = FIND;
            }
            FIND if self.search.is_some() => self.focus = FIND,
            FIND => {
                self.goto(Graphics);
                self.search = Some(String::new());
                self.focus = FIND;
            }
            WHY => self.why = !self.why,
            FIX => {
                let (mut o, mut g) = (Map::new(), Map::new());
                for (k, v) in &self.guard.edits {
                    let def = self.release.as_ref().context("Read only")?.catalog.get(k)?;
                    (if def.owner == "game" { &mut g } else { &mut o })
                        .insert(k.clone(), v.clone());
                }
                self.changed = self.guard.edits.keys().cloned().collect();
                ensure!(!self.changed.is_empty(), "Review launch overrides");
                self.save(o, g, "Conflict fixed")?;
                self.guard = self.guard()?;
                if !self.guard.blocked.is_empty() || !self.guard.edits.is_empty() {
                    self.message = "Changes saved · Review remaining conflicts".into();
                }
                self.flash = self.now() + 1.4;
                self.focus = ROW + 2;
            }
            MOTION => {
                self.save(
                    Map::from([(
                        "launcher_reduce".into(),
                        if self.reduce { "off" } else { "on" }.into(),
                    )]),
                    Map::new(),
                    "Motion preference saved",
                )?;
                self.reduce = !self.reduce;
            }
            HISTORY => {
                self.snapshots = store::snapshots(&root)?;
                self.goto(History)
            }
            ENV => {
                self.env = frontier::env_file(&root)?;
                self.goto(Overrides)
            }
            SHADERS => self.goto(Shader),
            MORE => self.offset += 7,
            PREV => self.offset = self.offset.saturating_sub(7),
            UNDO | RESTORE..=LAST_RESTORE => {
                self.check()?;
                let name = if id == UNDO {
                    self.undo.as_ref()
                } else {
                    self.snapshots.get(self.offset + (id - RESTORE) as usize)
                }
                .context("Snapshot not found")?;
                let id = store::restore(&root, name, id == UNDO)?;
                self.reload()?;
                self.reduce = self
                    .options
                    .get("launcher_reduce")
                    .is_some_and(|v| v == "on");
                self.flash = 0.;
                self.toast("Settings restored".into(), id)
            }
            ROW..RESTORE if self.page == Niche => {
                let i = (id - ROW) as usize;
                ensure!(
                    self.presets()
                        && self
                            .rows()
                            .iter()
                            .skip(self.offset)
                            .take(7)
                            .any(|&row| row == i),
                    "Setting unavailable"
                );
                let f = self.row(i);
                if !f.choices.contains('|') {
                    self.list_edit = Some((i, String::new()));
                    self.focus = id;
                } else {
                    let current = self.value(f);
                    let choices: Vec<_> = f.choices.split('|').collect();
                    let next = choices
                        .iter()
                        .position(|&v| v.eq_ignore_ascii_case(current))
                        .map_or(0, |n| {
                            (n as i32 + dir).rem_euclid(choices.len() as i32) as usize
                        });
                    self.stage(
                        Map::from([(f.key.into(), choices[next].into())]),
                        Map::new(),
                        "Setting saved",
                    )?;
                }
            }
            ROW..RESTORE if (id - ROW) < FIELDS.len() as u32 => {
                let f = FIELDS[(id - ROW) as usize];
                ensure!(self.editable(f), "Setting unavailable");
                let current = self.value(f);
                if f.key == "hdr_paper_white" {
                    let n = fraction
                        .map(|x| 80 + (420. * x).round() as i32)
                        .unwrap_or_else(|| current.parse::<i32>().unwrap_or(150) + dir * 5);
                    self.update(f, &n.clamp(80, 500).to_string())?;
                } else {
                    let values: Vec<_> = f
                        .choices
                        .split('|')
                        .filter(|v| {
                            !(f.key == "launcher_pacing"
                                && *v == "auto"
                                && self.hw.refresh.is_none())
                                && (*v != "custom" || self.presets())
                        })
                        .collect();
                    let index = values
                        .iter()
                        .position(|&s| s == current)
                        .unwrap_or(values.len() - 1);
                    let v = values[(index as i32 + dir).rem_euclid(values.len() as i32) as usize];
                    if v == "custom" {
                        self.custom = Some(String::new());
                        self.focus = id
                    } else {
                        self.update(f, v)?
                    }
                }
            }
            STEAM if self.page == Setup(3) => self.first_steam = !self.first_steam,
            CONSENT => self.close_steam = !self.close_steam,
            STEAM => self.tool(id)?,
            ACCOUNT => {
                if !self.steam.is_empty() {
                    self.account = (self.account + 1) % self.steam.len();
                    self.check_steam();
                }
            }
            INCLUDE_SAVE if self.page == Tools => self.include_save = !self.include_save,
            #[cfg(windows)]
            DESKTOP if self.page == Tools => {
                self.check()?;
                ensure!(
                    !self.smoke,
                    "Desktop shortcuts unavailable during smoke tests"
                );
                desktop::create(&root, &desktop::folder()?)?;
                self.toast("Desktop shortcut created".into(), None);
            }
            REPORT => {
                let include_save = std::mem::take(&mut self.include_save);
                let version = self.version.clone();
                self.start("Creating report", move |_| {
                    let canaries = report::runtime_canaries(&root);
                    Ok(Job::Report(report::build(report::ReportPlan {
                        root: &root,
                        include_save,
                        version: &version,
                        canaries: &canaries.iter().map(String::as_str).collect::<Vec<_>>(),
                    })?))
                })?;
            }
            ISSUE => {
                return Ok(Action::Draft(
                    self.issue.clone().context("Create a report first")?,
                ));
            }
            #[cfg(windows)]
            HEAP => {
                self.check()?;
                let mut r = self.heap.clone().context("No NVIDIA profile")?;
                self.start("Updating NVIDIA profile", move |_| {
                    let retry = r.state != nv_heap::State::Offer;
                    r.fix_once(&root, &nv_heap::profile_dir()?, retry)?;
                    Ok(Job::Heap(r))
                })?
            }
            _ => {}
        }
        Ok(Action::None)
    }
    fn tool(&mut self, _id: u32) -> Result<()> {
        self.check()?;
        let art = self.art.clone();
        let (steam, account) = self
            .steam
            .get(self.account)
            .context("No Steam account found. Sign into Steam once and restart the launcher.")?
            .clone();
        let exe = self.root.join("larp-launcher.exe");
        let smoke = self.smoke;
        let consent = std::mem::take(&mut self.close_steam);
        self.start("Adding Steam shortcut", move |_| {
            ensure!(exe.is_file(), "Use the filename larp-launcher.exe");
            let plan = steam::Install {
                steam: &steam,
                account,
                exe: &exe,
                art: &[art],
                proton: false,
            };
            if smoke {
                steam::smoke_install(plan)?;
            } else {
                steam::apply_with_consent(plan, consent)?;
            }
            Ok(Job::Steam)
        })
    }
    pub fn publish(&mut self, h: &HitMap, mask: u32) {
        self.displayed = self.packet.stamp();
        self.hits.copy_display(h);
        self.mask = mask;
    }
    pub fn soft_publish(&mut self) {
        self.displayed = self.packet.stamp();
        self.hits.copy_display(self.packet.hits());
        self.mask = self.packet.slot_mask();
    }
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub fn polling(&self) -> bool {
        self.busy()
            || self.probe.is_some()
            || self.pending.is_some()
            || self.cleanup.pending()
            || self.cleanup.armed()
    }
    pub fn clear_pointer(&mut self, leave: bool) {
        if leave {
            self.pointer = None;
            if self.hover == Some(self.focus) {
                self.focus = 0;
            }
            self.hover = None
        } else {
            self.down = None
        }
    }
    pub fn preflight(&mut self) -> Result<()> {
        self.flush()?;
        if let Some(reason) = &self.banner {
            bail!("{reason}")
        }
        if let Err(e) = launch::preflight(&self.root, &self.hw) {
            let reason = format!("{e:#}");
            if reason.contains("Select target executable") {
                self.game = None;
                self.persisted = false;
                self.goto(Page::Setup(1));
            } else if reason.contains("conflict") {
                self.goto(Page::Graphics);
                self.advanced = false;
                self.reload()?;
            } else if reason.contains("Refresh") || reason.contains("display rate") {
                self.goto(Page::Display)
            }
            return Err(e);
        }
        Ok(())
    }
    pub fn input(&mut self, input: Input) -> Result<Action> {
        if let Input::Move(x, y) | Input::Down(x, y) | Input::Up(x, y) = input {
            let prev = self.pointer.replace((x, y));
            if matches!(input, Input::Move(..))
                && (prev == Some((x, y)) || (prev.is_none() && self.mode != InputMode::Pointer))
            {
                return Ok(Action::None);
            }
        }
        let mode = match input {
            Input::Move(..) | Input::Down(..) | Input::Up(..) => InputMode::Pointer,
            Input::Pad(_) => InputMode::Gamepad,
            _ => InputMode::Keyboard,
        };
        if mode != self.mode {
            self.reset_focus();
            self.hover = None;
            self.mode = mode;
        }
        let hit = |x, y| self.hits.test(x, y, self.displayed, self.mask);
        if let Input::Down(x, y) | Input::Up(x, y) = input {
            self.hover = hit(x, y).map(|h| h.node);
        }
        let key = match input {
            Input::Move(x, y) => {
                self.hover = hit(x, y).map(|h| h.node);
                if let Some(h) = hit(x, y) {
                    self.focus = h.node;
                }
                return Ok(Action::None);
            }
            Input::Down(x, y) => {
                self.save_error = None;
                self.down = hit(x, y).map(|h| (h.node, h.part));
                return Ok(Action::None);
            }
            Input::Up(x, y) => {
                let h = hit(x, y);
                if let Some(h) = h.filter(|h| Some((h.node, h.part)) == self.down.take()) {
                    self.list_edit = None;
                    self.focus = h.node;
                    if h.part == Part::Label {
                        self.why = true;
                        return Ok(Action::None);
                    }
                    if self.custom.is_some() && h.node == ROW + 18 {
                        if h.part == Part::Value {
                            return Ok(Action::None);
                        }
                        return self.input(Input::Key(if h.part == Part::StepLeft {
                            37
                        } else {
                            39
                        }));
                    }
                    self.custom = None;
                    return self.activate(
                        h.node,
                        if h.part == Part::StepLeft { -1 } else { 1 },
                        (h.part == Part::SliderTrack)
                            .then(|| ((x - h.rect.x) / h.rect.w).clamp(0., 1.)),
                    );
                }
                self.down = None;
                return Ok(Action::None);
            }
            Input::Search => return self.activate(FIND, 1, None),
            Input::Char(c) => {
                if let Some((_, s)) = &mut self.list_edit {
                    if (c.is_ascii_alphanumeric() || matches!(c, ',' | '-')) && s.len() < 256 {
                        s.push(c);
                    }
                } else if let Some(s) = &mut self.custom {
                    if c.is_ascii_digit() && s.len() < 4 {
                        s.push(c)
                    }
                } else if let Some(s) = &mut self.search
                    && !c.is_control()
                    && s.len() < 32
                {
                    s.push(c);
                    self.offset = 0;
                }
                return Ok(Action::None);
            }
            Input::Pad(b) => match b {
                1 => 38,
                2 => 40,
                4 => 37,
                8 => 39,
                4096 => 13,
                8192 if self.page == Page::Home
                    || (self.page == Page::Setup(1) && !self.persisted) =>
                {
                    self.toast("Press Esc to quit".into(), None);
                    return Ok(Action::None);
                }
                8192 => 27,
                256 | 512 => {
                    if let Some(i) = PAGES.iter().position(|p| *p == self.page) {
                        self.goto(PAGES[(i + if b == 256 { 4 } else { 1 }) % 5]);
                    }
                    return Ok(Action::None);
                }
                _ => 0,
            },
            Input::Key(k) => k,
        };
        if let Some((i, s)) = &mut self.list_edit {
            match key {
                8 => {
                    s.pop();
                }
                27 => self.list_edit = None,
                13 => {
                    let (i, mut value) = (*i, s.clone());
                    let f = self.row(i);
                    if value.is_empty() {
                        value = f.choices.into();
                    }
                    ensure!(
                        regex::Regex::new(&self.legacy.plan.options[f.key][1])?.is_match(&value),
                        "Check the IDs and separate them with commas"
                    );
                    self.stage(
                        Map::from([(f.key.into(), value)]),
                        Map::new(),
                        "Setting saved",
                    )?;
                    self.list_edit = None;
                }
                _ => {}
            }
            return Ok(Action::None);
        }
        if let Some(s) = &mut self.custom {
            match key {
                8 => {
                    s.pop();
                }
                27 => self.custom = None,
                37 | 39 => {
                    let start = s
                        .parse::<i32>()
                        .ok()
                        .or_else(|| self.settings.get("frame_rate")?.parse().ok())
                        .unwrap_or(60);
                    *s = (start + if key == 37 { -5 } else { 5 })
                        .clamp(1, 1000)
                        .to_string()
                }
                13 => {
                    ensure!(frontier::custom_rate(s), "Enter 1 to 1000 fps");
                    let n = s.clone();
                    self.update(FIELDS[18], &n)?;
                    self.custom = None
                }
                _ => {}
            }
            return Ok(Action::None);
        }
        self.hover = None;
        if key == 13 && self.search.is_some() && self.focus == FIND {
            if let Some(&i) = self.rows().first() {
                self.offset = 0;
                self.focus = ROW + i as u32;
            }
            return Ok(Action::None);
        }
        if key == 8
            && let Some(s) = &mut self.search
        {
            s.pop();
            self.offset = 0;
            return Ok(Action::None);
        }
        if key == 27 {
            if self.search.take().is_some() {
                self.offset = 0;
                self.focus = if self.page == Page::Niche {
                    FIND
                } else {
                    SIMPLE
                };
                return Ok(Action::None);
            }
            if self.page == Page::Home {
                return Ok(Action::Quit);
            }
            return self.activate(BACK, 1, None);
        }
        let mut ids: Vec<_> = self
            .hits
            .iter()
            .filter(|h| h.slot & self.mask != 0)
            .map(|h| h.node)
            .collect();
        ids.dedup();
        if ids.is_empty() {
            return Ok(Action::None);
        }
        let i = ids.iter().position(|v| *v == self.focus);
        if i.is_some()
            && (key == 13 || matches!(key, 37 | 39) && (ROW..RESTORE).contains(&self.focus))
        {
            return self.activate(self.focus, if key == 37 { -1 } else { 1 }, None);
        }
        if matches!(key, 9 | 37..=40) {
            let step = if matches!(key, 37 | 38) {
                ids.len() - 1
            } else {
                1
            };
            self.focus = ids[i.map_or(0, |i| (i + step) % ids.len())];
        }
        Ok(Action::None)
    }
}

impl AppState {
    pub fn software(&self) -> Image {
        larp_ui::raster::render(
            &self.packet,
            &self.backdrop,
            self.text.as_ref().unwrap().atlas().pixels(),
            larp_ui::text::ATLAS_SIZE,
            Default::default(),
        )
    }
}
