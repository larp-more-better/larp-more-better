//! Editable keyboard / mouse bindings for the Controls pages.
//!
//! `lmb.toml` stores them under `[controls.bindings]`. Older VODKA-style files used
//! button aliases (`A`, `B`, `X`, `Y`, `RB`, ...) or canonical aliases; both surfaces
//! (launcher and in-game F10 editor) present the same action list and resolve the same
//! effective value, while writes always target the canonical key.

use crate::toml::LmbDoc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindDef {
    /// Canonical key written to `[controls.bindings]`.
    pub key: &'static str,
    pub label: &'static str,
    /// Lower-case aliases the engine accepts for this action.
    pub aliases: &'static [&'static str],
    pub default: &'static str,
    pub about: &'static str,
}

macro_rules! bind {
    ($key:literal, $label:literal, $default:literal, $about:literal, [$($alias:literal),* $(,)?]) => {
        BindDef { key: $key, label: $label, aliases: &[$($alias),*], default: $default, about: $about }
    };
}

/// The same order and canonical names as `gameinput::mouse::CONTROLS`.
pub const BINDINGS: &[BindDef] = &[
    bind!("move_up", "Move up", "W", "On foot, and throttle / forward.", ["moveup"]),
    bind!("move_down", "Move down", "S", "On foot, and brake / reverse while driving.", ["movedown"]),
    bind!("move_left", "Move left", "A", "On foot, and steer left.", ["moveleft"]),
    bind!("move_right", "Move right", "D", "On foot, and steer right.", ["moveright"]),
    bind!("sprint", "Sprint", "SHIFT", "Sprint / run (also confirms menus on the pad A button).", ["a"]),
    bind!("jump", "Jump / melee", "SPACE", "Jump, climb and melee (pad X button).", ["x"]),
    bind!("reload", "Reload", "R", "Reload, cancel and back (pad B button).", ["b"]),
    bind!("enter_vehicle", "Enter / exit vehicle", "F", "Get in or out of a vehicle (pad Y button).", ["y"]),
    bind!("interact", "Interact", "E", "Context actions and the D-pad Right prompt.", []),
    bind!("weapon_wheel", "Weapon wheel", "TAB", "Open the weapon wheel / loadout (pad LB).", ["lb"]),
    bind!("cover", "Cover", "Q", "Take cover, or fire from a vehicle (pad RB).", ["rb"]),
    bind!("crouch", "Crouch / stealth", "CTRL", "Crouch / stealth (pad LS click).", ["ls", "walkrunsprint", "walk_run_sprint"]),
    bind!("look_behind", "Look behind", "C", "Look behind the camera (pad RS click).", ["rs"]),
    bind!("focus", "Focus / special", "CAPSLOCK", "Pad LS + RS together.", []),
    bind!("menu", "Pause menu", "ESC", "Open the pause menu.", ["start"]),
    bind!("view", "View / map", "V", "Switch camera / open the map (pad View).", ["back", "select"]),
    bind!("dpad_up", "D-pad up", "UP", "Phone / quick navigation up.", ["dpadup"]),
    bind!("dpad_down", "D-pad down", "DOWN", "Phone / quick navigation down.", ["dpaddown"]),
    bind!("dpad_left", "D-pad left", "LEFT", "Phone / radio menu left.", ["dpadleft"]),
    bind!("dpad_right", "D-pad right", "RIGHT", "Phone / vehicle menu / interact right.", ["dpadright"]),
    bind!("shoot_key", "Shoot / accelerate", "MOUSE1", "Fire on foot, throttle while driving (pad RT).", ["rt"]),
    bind!("aim_key", "Aim / brake", "MOUSE2", "Aim on foot, brake / reverse while driving (pad LT).", ["lt"]),
    bind!("partial_trigger", "Half trigger", "N", "Half press for gym / drill minigames.", ["half_trigger", "halftrigger"]),
    bind!("vehicle_throttle", "Vehicle throttle", "W", "Accelerate in vehicles.", ["input_veh_accelerate", "input_veh_car_accelerate"]),
    bind!("vehicle_brake", "Vehicle brake", "S", "Brake / reverse in vehicles.", ["input_veh_brake", "input_veh_car_brake"]),
    bind!("handbrake", "Handbrake", "SPACE", "Handbrake while driving.", []),
    bind!("right_stick_mouse", "Right stick mouse", "ALT", "Hold to steer the right stick with the mouse.", ["rightstickmouse"]),
    bind!("walk", "Walk", "NONE", "Hold to walk slowly.", []),
    bind!("horn", "Horn", "NONE", "Horn while driving.", []),
    bind!("radio_wheel", "Radio wheel", "NONE", "Radio / vehicle menu while driving.", []),
    bind!("headlights", "Headlights", "NONE", "Toggle headlights while driving.", []),
    bind!("left_stick_drag", "Mouse drag left stick", "MOUSE5", "Hold and move the mouse to push the left stick.", []),
    bind!("right_stick_drag", "Mouse drag right stick", "MOUSE4", "Hold and move the mouse to push the right stick.", []),
    bind!("flight_throttle_up", "Aircraft throttle up", "NUMADD", "Increase throttle in the pilot seat.", []),
    bind!("flight_throttle_down", "Aircraft throttle down", "NUMSUBTRACT", "Decrease throttle in the pilot seat.", []),
    bind!("flight_yaw_left", "Aircraft yaw left", "Q", "Yaw left in the pilot seat.", []),
    bind!("flight_yaw_right", "Aircraft yaw right", "E", "Yaw right in the pilot seat.", []),
    bind!("flight_pitch_down", "Aircraft pitch forward", "W", "Push the nose down.", []),
    bind!("flight_pitch_up", "Aircraft pitch back", "S", "Pull the nose up.", []),
    bind!("flight_roll_left", "Aircraft roll left", "A", "Roll left.", []),
    bind!("flight_roll_right", "Aircraft roll right", "D", "Roll right.", []),
    bind!("flight_fire", "Aircraft fire", "SPACE", "Fire aircraft weapons.", []),
    bind!("flight_gear", "Aircraft landing gear", "G", "Raise or lower the landing gear.", []),
    bind!("flight_look", "Aircraft look-around", "NONE", "Hold in the pilot seat to look around while the mouse steers the aircraft.", ["plane_look_key"]),
    bind!("flight_engage", "Aircraft mouse flight (hold)", "NONE", "Hold in the pilot seat to steer the aircraft with the mouse; release to turn the camera.", ["mouse_flight", "flight_mouse_hold"]),
];

pub fn find(key: &str) -> Option<&'static BindDef> {
    let key = key.trim().to_ascii_lowercase();
    BINDINGS.iter().find(|d| d.key == key)
}

/// Effective value of `def` from the raw `[controls.bindings]` table, matching the
/// engine's precedence: explicit canonical key first, then aliases in listed order.
/// Keys are compared case-insensitively (legacy files mix `A` and `a`).
pub fn effective(doc: &LmbDoc, def: &BindDef) -> String {
    let mut entries: Vec<(String, String)> = Vec::new();
    for (k, v) in doc.section("controls.bindings") {
        if let Some(s) = v.as_str() {
            entries.push((k.to_ascii_lowercase(), s.to_owned()));
        }
    }
    let lookup = |name: &str| {
        entries
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    lookup(def.key)
        .or_else(|| def.aliases.iter().find_map(|a| lookup(a)))
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| def.default.to_owned())
}

pub fn search_text(def: &BindDef) -> String {
    format!(
        "{} {} {} key binding keybind controls {}",
        def.key, def.label, def.default, def.about
    )
    .replace(['_', '-'], " ")
    .to_lowercase()
}
