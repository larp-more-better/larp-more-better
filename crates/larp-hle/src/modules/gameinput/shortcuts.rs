//! Pad shortcuts (`pad-shortcuts.ini` in the install folder): hold the
//! DualSense's PS button and press another button to run a shortcut (Larp's
//! first-person view, or a key for a mod), or press the mute button alone.
//! PS and mute are not console pad buttons, so the title never gets them; a
//! button pressed while PS is held is kept from the title until it is let go.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

use super::{A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW, X, Y};

/// The PlayStation button (a host-only bit, above the console's buttons).
pub(crate) const PS: u32 = 0x1_0000;
/// The DualSense's microphone mute button (host-only, like [`PS`]).
pub(crate) const MUTE: u32 = 0x2_0000;
/// The host-only bits, never passed to the title.
pub(crate) const HOST_ONLY: u32 = PS | MUTE;

/// Names in the file, then the name the hint shows.
const BUTTONS: [(&[&str], u32, &str); 14] = [
    (&["CROSS", "A"], A, "Cross"),
    (&["CIRCLE", "B"], B, "Circle"),
    (&["SQUARE", "X"], X, "Square"),
    (&["TRIANGLE", "Y"], Y, "Triangle"),
    (&["UP"], UP, "Up"),
    (&["DOWN"], DOWN, "Down"),
    (&["LEFT"], LEFT, "Left"),
    (&["RIGHT"], RIGHT, "Right"),
    (&["L1"], LEFT_SHOULDER, "L1"),
    (&["R1"], RIGHT_SHOULDER, "R1"),
    (&["L3"], LEFT_STICK, "L3"),
    (&["R3"], RIGHT_STICK, "R3"),
    (&["OPTIONS"], MENU, "Options"),
    (&["CREATE"], VIEW, "Create"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Larp's first-person view, switched as F7 does.
    FirstPerson,
    /// A key (virtual-key code) held for as long as the shortcut is.
    Key(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shortcut {
    /// One button bit (a console button, or [`MUTE`]).
    pub button: u32,
    /// Fired only while [`PS`] is held.
    pub with_ps: bool,
    pub action: Action,
    /// Shown in the hint; empty: not shown.
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Config {
    pub shortcuts: Vec<Shortcut>,
}

/// The shortcuts when there is no `pad-shortcuts.ini`.
pub(crate) fn defaults() -> Config {
    Config {
        shortcuts: vec![
            Shortcut { button: B, with_ps: true, action: Action::FirstPerson, label: "First person".to_owned() },
            Shortcut { button: MUTE, with_ps: false, action: Action::FirstPerson, label: String::new() },
        ],
    }
}

fn button(name: &str) -> Option<u32> {
    BUTTONS.iter().find(|(names, ..)| names.iter().any(|n| n.eq_ignore_ascii_case(name))).map(|&(_, bit, _)| bit)
}

fn button_name(bit: u32) -> &'static str {
    BUTTONS.iter().find(|&&(_, b, _)| b == bit).map_or("?", |&(.., name)| name)
}

fn parse_line(line: &str) -> Result<Shortcut, String> {
    let (trigger, rest) = line.split_once('=').ok_or("no `=`")?;
    let (action, label) = rest.split_once('|').unwrap_or((rest, ""));
    let parts: Vec<&str> = trigger.split('+').map(str::trim).collect();
    let (bit, with_ps) = match parts.as_slice() {
        [one] if one.eq_ignore_ascii_case("MUTE") => (MUTE, false),
        [one] if one.eq_ignore_ascii_case("PS") => return Err("PS needs a second button (PS+SQUARE)".into()),
        [one] => return Err(format!("`{one}` without PS would also reach the game: write PS+{one}")),
        [ps, other] if ps.eq_ignore_ascii_case("PS") => {
            (button(other).ok_or_else(|| format!("unknown button `{other}`"))?, true)
        }
        _ => return Err(format!("`{}`: one button after PS", trigger.trim())),
    };
    let action = action.trim();
    let action = if action.eq_ignore_ascii_case("first_person") {
        Action::FirstPerson
    } else {
        // Keyboard keys only: below 0x08 are the mouse buttons.
        match super::mouse::parse_vk(action) {
            Some(vk) if vk >= 0x08 => Action::Key(vk),
            _ => return Err(format!("unknown action `{action}` (first_person or a key such as F3)")),
        }
    };
    Ok(Shortcut { button: bit, with_ps, action, label: label.trim().to_owned() })
}

/// Reads a `pad-shortcuts.ini`: one `BUTTONS = ACTION [| LABEL]` per line,
/// `;` or `#` comments. Returns the shortcuts and a message per line skipped.
pub(crate) fn parse(text: &str) -> (Config, Vec<String>) {
    let mut config = Config::default();
    let mut skipped = Vec::new();
    for (n, line) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let line = line.split([';', '#']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        match parse_line(line) {
            Ok(s) if config.shortcuts.iter().any(|o| o.button == s.button && o.with_ps == s.with_ps) => {
                skipped.push(format!("line {}: `{line}`: that button already has a shortcut", n + 1));
            }
            Ok(s) => config.shortcuts.push(s),
            Err(why) => skipped.push(format!("line {}: `{line}`: {why}", n + 1)),
        }
    }
    (config, skipped)
}

/// What one poll of the pads asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Step {
    /// Buttons to take out of every pad's state before the title sees it.
    pub withhold: u32,
    /// A [`Action::FirstPerson`] shortcut is held.
    pub first_person: bool,
    /// Keys to press now, then keys to let go now.
    pub keys_down: Vec<u8>,
    pub keys_up: Vec<u8>,
    /// The hint line while PS is held, `None` otherwise.
    pub hint: Option<String>,
}

/// The shortcut layer's state between polls.
pub(crate) struct Layer {
    config: Config,
    hint: Option<String>,
    /// The buttons last poll.
    before: u32,
    /// The shortcuts running (indexes into the config), each until its button is let go.
    running: Vec<usize>,
}

impl Layer {
    pub(crate) fn new(config: Config) -> Self {
        let labels: Vec<String> = config
            .shortcuts
            .iter()
            .filter(|s| s.with_ps && !s.label.is_empty())
            .map(|s| format!("{} {}", button_name(s.button), s.label))
            .collect();
        let hint = (!labels.is_empty()).then(|| format!("Hold PS:  {}", labels.join("   ")));
        Self { config, hint, before: 0, running: Vec::new() }
    }

    /// One poll: `buttons` is every host pad's buttons together, the
    /// host-only bits included.
    pub(crate) fn step(&mut self, buttons: u32) -> Step {
        let pressed = buttons & !self.before;
        let ps = buttons & PS != 0;
        let mut step = Step { withhold: HOST_ONLY, ..Step::default() };
        let shortcuts = &self.config.shortcuts;
        self.running.retain(|&i| {
            let held = buttons & shortcuts[i].button != 0;
            if !held && let Action::Key(vk) = shortcuts[i].action {
                step.keys_up.push(vk);
            }
            held
        });
        for (i, s) in shortcuts.iter().enumerate() {
            if pressed & s.button != 0 && (!s.with_ps || ps) {
                self.running.push(i);
                if let Action::Key(vk) = s.action {
                    step.keys_down.push(vk);
                }
            }
        }
        for &i in &self.running {
            step.withhold |= shortcuts[i].button;
            step.first_person |= shortcuts[i].action == Action::FirstPerson;
        }
        step.hint = if ps { self.hint.clone() } else { None };
        self.before = buttons;
        step
    }
}

/// The layer for the host's pads, made from the file at the first poll.
static LAYER: LazyLock<Mutex<Layer>> = LazyLock::new(|| Mutex::new(Layer::new(load())));
/// The hint is on screen.
static SHOWN: AtomicBool = AtomicBool::new(false);

/// `pad-shortcuts.ini` in the install folder (above `bin`).
fn file() -> std::path::PathBuf {
    let root = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.to_path_buf()));
    root.unwrap_or_default().join("pad-shortcuts.ini")
}

fn load() -> Config {
    let path = file();
    match std::fs::read(&path) {
        Ok(bytes) => {
            let (config, skipped) = parse(&super::mouse::decode_controls(&bytes));
            for why in &skipped {
                tracing::warn!("pad shortcuts: {} {why}: skipped", path.display());
            }
            tracing::info!("pad shortcuts: {} from {}", config.shortcuts.len(), path.display());
            config
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!("pad shortcuts: no {}: the built-in ones", path.display());
            defaults()
        }
        Err(e) => {
            tracing::error!("pad shortcuts: reading {} failed ({e}): none", path.display());
            Config::default()
        }
    }
}

/// Runs the layer for one poll of the host's pads (every pad's buttons
/// together): presses and lets go its keys, shows or hides the hint, and
/// returns what the title must not get and whether first person is held.
pub(super) fn poll(buttons: u32) -> Step {
    let step = LAYER.lock().unwrap_or_else(PoisonError::into_inner).step(buttons);
    // Keys only go to the game's window: behind another program a shortcut still keeps its button from the game
    // but presses nothing (its key-up, harmless, still goes out).
    let down: &[u8] = if super::host::focused() { &step.keys_down } else { &[] };
    for &vk in down {
        tracing::info!("pad shortcuts: key {vk:#04x} down");
    }
    send_keys(down, &step.keys_up);
    if SHOWN.swap(step.hint.is_some(), Ordering::Relaxed) != step.hint.is_some() {
        match &step.hint {
            Some(text) => larp_gpu::overlay::show_hint(hint_panel(text)),
            None => larp_gpu::overlay::hide_hint(),
        }
    }
    step
}

fn hint_panel(text: &str) -> larp_gpu::overlay::Panel {
    use larp_gpu::overlay::{Band, Panel, Row, Span, Tone};
    Panel {
        columns: 0,
        rows: vec![Row { band: Band::Plain, spans: vec![Span { column: 1, text: text.to_owned(), tone: Tone::Text }] }],
    }
    .fit(0)
}

fn send_keys(down: &[u8], up: &[u8]) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput,
    };
    let input = |vk: u8, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: u16::from(vk),
                // SAFETY: plain query.
                wScan: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs: Vec<INPUT> =
        down.iter().map(|&vk| input(vk, 0)).chain(up.iter().map(|&vk| input(vk, KEYEVENTF_KEYUP))).collect();
    if inputs.is_empty() {
        return;
    }
    // SAFETY: a filled array of keyboard inputs and its element size.
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        tracing::error!("pad shortcuts: SendInput sent {sent} of {} key events", inputs.len());
    }
}

#[cfg(test)]
mod tests;
