use super::*;
use super::super::playstation::{Sony, parse as parse_report};
use super::super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP,
    VIEW, X, Y,
};

const F1: u8 = 0x70;
const F3: u8 = 0x72;
const F4: u8 = 0x73;
const F12: u8 = 0x7B;

const CROSS_BIT: u8 = 0x20;
const PS_BIT: u8 = 0x01;
const TOUCHPAD_BIT: u8 = 0x02;
const MUTE_BIT: u8 = 0x04;

fn report(pad: Sony, bluetooth: bool, first: u8, third: u8) -> Vec<u8> {
    let (len, id, sticks, buttons) = match (pad, bluetooth) {
        (Sony::DualSense, false) => (64, 0x01, 1, 8),
        (Sony::DualSense, true) => (78, 0x31, 2, 9),
        (Sony::DualShock4, _) => (64, 0x01, 1, 5),
    };
    let mut r = vec![0u8; len];
    r[0] = id;
    for b in &mut r[sticks..sticks + 4] {
        *b = 128;
    }
    r[buttons] = 0x08 | first;
    r[buttons + 2] = third;
    r
}

fn buttons_of(pad: Sony, bluetooth: bool, first: u8, third: u8) -> u32 {
    parse_report(pad, &report(pad, bluetooth, first, third), bluetooth)
        .expect("report decodes")
        .buttons
}

fn shortcut(button: u32, with_ps: bool, action: Action, label: &str) -> Shortcut {
    Shortcut { button, with_ps, action, label: label.to_string() }
}

fn standard() -> Config {
    Config {
        shortcuts: vec![
            shortcut(X, true, Action::Key(F3), "Mod menu"),
            shortcut(B, true, Action::FirstPerson, "First person"),
            shortcut(MUTE, false, Action::FirstPerson, ""),
        ],
    }
}

fn run(config: Config, inputs: &[u32]) -> Vec<Step> {
    let mut layer = Layer::new(config);
    inputs.iter().map(|&b| layer.step(b)).collect()
}

fn only(text: &str) -> Shortcut {
    let (config, messages) = parse(text);
    assert!(messages.is_empty(), "unexpected messages: {messages:?}");
    assert_eq!(config.shortcuts.len(), 1, "{:?}", config.shortcuts);
    config.shortcuts[0].clone()
}

#[test]
fn dualsense_usb_ps_and_mute_bits_decode() {
    let ps = buttons_of(Sony::DualSense, false, 0, PS_BIT);
    assert_ne!(ps & PS, 0);
    assert_eq!(ps & MUTE, 0);
    let mute = buttons_of(Sony::DualSense, false, 0, MUTE_BIT);
    assert_ne!(mute & MUTE, 0);
    assert_eq!(mute & PS, 0);
}

#[test]
fn dualsense_bluetooth_ps_and_mute_bits_decode() {
    let ps = buttons_of(Sony::DualSense, true, 0, PS_BIT);
    assert_ne!(ps & PS, 0);
    assert_eq!(ps & MUTE, 0);
    let mute = buttons_of(Sony::DualSense, true, 0, MUTE_BIT);
    assert_ne!(mute & MUTE, 0);
    assert_eq!(mute & PS, 0);
}

#[test]
fn dualshock4_ps_bit_decodes() {
    let ps = buttons_of(Sony::DualShock4, false, 0, PS_BIT);
    assert_ne!(ps & PS, 0);
}

#[test]
fn dualshock4_frame_counter_is_never_mute_or_ps() {
    let counter = buttons_of(Sony::DualShock4, false, 0, 0xFC);
    assert_eq!(counter & HOST_ONLY, 0);
    let counter_and_ps = buttons_of(Sony::DualShock4, false, 0, 0xFD);
    assert_ne!(counter_and_ps & PS, 0);
    assert_eq!(counter_and_ps & MUTE, 0);
}

fn dualsense_short_bluetooth_buttons(third: u8) -> u32 {
    let mut r = vec![0u8; 64];
    r[0] = 0x01;
    for b in &mut r[1..5] {
        *b = 128;
    }
    r[5] = 0x08;
    r[7] = third;
    parse_report(Sony::DualSense, &r, true).expect("report decodes").buttons
}

#[test]
fn dualsense_short_bluetooth_frame_counter_is_never_mute() {
    let counter = dualsense_short_bluetooth_buttons(0xFC);
    assert_eq!(counter & HOST_ONLY, 0);
    let counter_and_ps = dualsense_short_bluetooth_buttons(0xFD);
    assert_ne!(counter_and_ps & PS, 0);
    assert_eq!(counter_and_ps & MUTE, 0);
}

#[test]
fn no_host_bits_without_ps_or_mute_pressed() {
    for (pad, bt) in [(Sony::DualSense, false), (Sony::DualSense, true), (Sony::DualShock4, false)] {
        assert_eq!(buttons_of(pad, bt, 0, 0) & HOST_ONLY, 0, "{pad:?} bt={bt}");
    }
}

#[test]
fn touchpad_click_is_view_and_never_ps_or_mute() {
    for (pad, bt) in [(Sony::DualSense, false), (Sony::DualSense, true), (Sony::DualShock4, false)] {
        let b = buttons_of(pad, bt, 0, TOUCHPAD_BIT);
        assert_ne!(b & VIEW, 0, "{pad:?} bt={bt}");
        assert_eq!(b & HOST_ONLY, 0, "{pad:?} bt={bt}");
    }
}

#[test]
fn cross_with_ps_keeps_cross() {
    for (pad, bt) in [(Sony::DualSense, false), (Sony::DualSense, true), (Sony::DualShock4, false)] {
        let alone = buttons_of(pad, bt, CROSS_BIT, 0);
        assert_eq!(alone, A, "{pad:?} bt={bt}");
        let with_ps = buttons_of(pad, bt, CROSS_BIT, PS_BIT);
        assert_eq!(with_ps, A | PS, "{pad:?} bt={bt}");
    }
}

#[test]
fn defaults_hold_the_documented_shortcuts() {
    let config = defaults();
    let has = |button: u32, with_ps: bool, action: Action| {
        config
            .shortcuts
            .iter()
            .any(|s| s.button == button && s.with_ps == with_ps && s.action == action)
    };
    assert!(has(B, true, Action::FirstPerson));
    assert!(has(MUTE, false, Action::FirstPerson));
}

#[test]
fn defaults_ps_shortcuts_all_have_labels() {
    for s in defaults().shortcuts.iter().filter(|s| s.with_ps) {
        assert!(!s.label.is_empty(), "{s:?}");
    }
}

#[test]
fn parse_ignores_blank_and_comment_lines_silently() {
    let (config, messages) = parse("\n   \n; a comment\n# another\n\t\n");
    assert!(config.shortcuts.is_empty());
    assert!(messages.is_empty(), "{messages:?}");

    let s = only("; header\n\nPS+SQUARE = F3 | Mod menu\n# trailer\n");
    assert_eq!(s.button, X);
}

#[test]
fn parse_ps_square_to_f3_with_label() {
    assert_eq!(only("PS+SQUARE = F3 | Mod menu"), shortcut(X, true, Action::Key(F3), "Mod menu"));
}

#[test]
fn parse_is_case_insensitive_and_ignores_spaces_around_separators() {
    assert_eq!(only("  ps + square=f3|Mod menu  "), shortcut(X, true, Action::Key(F3), "Mod menu"));
    assert_eq!(only("Ps+Square   =   F3   |   Mod menu"), shortcut(X, true, Action::Key(F3), "Mod menu"));
}

#[test]
fn parse_mute_to_first_person() {
    assert_eq!(only("MUTE = first_person"), shortcut(MUTE, false, Action::FirstPerson, ""));
    assert_eq!(only("mute = FIRST_PERSON"), shortcut(MUTE, false, Action::FirstPerson, ""));
}

#[test]
fn parse_label_is_optional() {
    assert_eq!(only("PS+CIRCLE = first_person"), shortcut(B, true, Action::FirstPerson, ""));
}

#[test]
fn parse_maps_every_button_name() {
    let names = [
        ("CROSS", A),
        ("A", A),
        ("CIRCLE", B),
        ("B", B),
        ("SQUARE", X),
        ("X", X),
        ("TRIANGLE", Y),
        ("Y", Y),
        ("UP", UP),
        ("DOWN", DOWN),
        ("LEFT", LEFT),
        ("RIGHT", RIGHT),
        ("L1", LEFT_SHOULDER),
        ("R1", RIGHT_SHOULDER),
        ("L3", LEFT_STICK),
        ("R3", RIGHT_STICK),
        ("OPTIONS", MENU),
        ("CREATE", VIEW),
    ];
    for (name, bit) in names {
        let s = only(&format!("PS+{name} = F3"));
        assert_eq!((s.button, s.with_ps), (bit, true), "{name}");
    }
}

#[test]
fn parse_maps_function_keys() {
    assert_eq!(only("PS+UP = F1").action, Action::Key(F1));
    assert_eq!(only("PS+UP = F12").action, Action::Key(F12));
    for n in 1..=12u8 {
        assert_eq!(only(&format!("PS+DOWN = F{n}")).action, Action::Key(0x6F + n), "F{n}");
    }
}

#[test]
fn parse_skips_each_bad_line_with_one_message_and_keeps_good_lines() {
    let bad_lines = [
        "PS+SQUARE F3",
        "PS+BANANA = F3",
        "PS+SQUARE = BANANA",
        "SQUARE = F3",
        "L3 = F3",
        "PS = F3",
        "PS+SQUARE+CIRCLE = F3",
        "PS+PS = F3",
    ];
    for bad in bad_lines {
        let text = format!("PS+CIRCLE = first_person | First person\n{bad}\nPS+TRIANGLE = F4 | Map\n");
        let (config, messages) = parse(&text);
        assert_eq!(messages.len(), 1, "{bad}: {messages:?}");
        assert!(
            messages[0].contains(bad) || messages[0].contains('2'),
            "{bad}: message names neither the line nor its number: {}",
            messages[0]
        );
        assert_eq!(
            config.shortcuts,
            vec![
                shortcut(B, true, Action::FirstPerson, "First person"),
                shortcut(Y, true, Action::Key(F4), "Map"),
            ],
            "{bad}"
        );
    }
}

#[test]
fn parse_several_bad_lines_give_one_message_each() {
    let (config, messages) = parse("SQUARE = F3\nPS+SQUARE = F3\nPS+BANANA = F3\nPS = F3\n");
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(config.shortcuts, vec![shortcut(X, true, Action::Key(F3), "")]);
}

#[test]
fn parse_duplicate_trigger_keeps_the_first() {
    let (config, messages) = parse("PS+SQUARE = F3\nPS+SQUARE = F4\n");
    assert_eq!(config.shortcuts, vec![shortcut(X, true, Action::Key(F3), "")]);
    assert_eq!(messages.len(), 1, "{messages:?}");
}

#[test]
fn parse_empty_text() {
    let (config, messages) = parse("");
    assert!(config.shortcuts.is_empty());
    assert!(messages.is_empty());
}

#[test]
fn withhold_always_contains_host_bits() {
    let inputs = [0, PS, PS | X, PS | X | B, X, 0, MUTE, MUTE | A, A, PS | MUTE, 0];
    for config in [standard(), Config::default()] {
        for (i, step) in run(config.clone(), &inputs).iter().enumerate() {
            assert_eq!(step.withhold & HOST_ONLY, HOST_ONLY, "step {i} with {config:?}");
        }
    }
}

#[test]
fn idle_step_is_empty_apart_from_host_bits() {
    let expected = Step { withhold: HOST_ONLY, ..Step::default() };
    for config in [standard(), Config::default()] {
        let steps = run(config, &[0, 0]);
        assert_eq!(steps[0], expected);
        assert_eq!(steps[1], expected);
    }
}

#[test]
fn holding_ps_shows_the_labels_and_letting_go_hides_them() {
    let steps = run(standard(), &[PS, PS, 0]);
    for step in &steps[..2] {
        let hint = step.hint.as_deref().expect("hint while PS is held");
        assert!(hint.contains("Mod menu"), "{hint}");
        assert!(hint.contains("First person"), "{hint}");
    }
    assert_eq!(steps[2].hint, None);
}

#[test]
fn holding_ps_without_labelled_ps_shortcuts_shows_no_hint() {
    let unlabelled = Config { shortcuts: vec![shortcut(X, true, Action::Key(F3), "")] };
    assert_eq!(run(unlabelled, &[PS])[0].hint, None);
    assert_eq!(run(Config::default(), &[PS])[0].hint, None);
}

#[test]
fn ps_then_square_presses_and_releases_the_key() {
    let steps = run(standard(), &[PS, PS | X, PS | X, PS | X, PS, 0]);

    assert!(steps[0].keys_down.is_empty());
    assert_eq!(steps[1].keys_down, vec![F3]);
    assert!(steps[1].keys_up.is_empty());
    assert_ne!(steps[1].withhold & X, 0);

    for step in &steps[2..4] {
        assert!(step.keys_down.is_empty());
        assert!(step.keys_up.is_empty());
        assert_ne!(step.withhold & X, 0);
    }

    assert_eq!(steps[4].keys_up, vec![F3]);
    assert!(steps[4].keys_down.is_empty());
    assert_eq!(steps[4].withhold & X, 0);

    assert!(steps[5].keys_up.is_empty());
    assert!(steps[5].keys_down.is_empty());
}

#[test]
fn releasing_ps_first_keeps_the_shortcut_until_its_button_is_let_go() {
    let steps = run(standard(), &[PS, PS | X, X, X, 0, 0]);
    assert_eq!(steps[1].keys_down, vec![F3]);
    for step in &steps[2..4] {
        assert_ne!(step.withhold & X, 0);
        assert!(step.keys_up.is_empty());
        assert!(step.keys_down.is_empty());
    }
    assert_eq!(steps[4].keys_up, vec![F3]);
    assert_eq!(steps[4].withhold & X, 0);
    assert!(steps[5].keys_up.is_empty());
}

#[test]
fn button_held_before_ps_stays_with_the_game() {
    let steps = run(standard(), &[X, X | PS, X | PS, X | PS, PS, 0]);
    for (i, step) in steps.iter().enumerate() {
        assert_eq!(step.withhold & X, 0, "step {i}");
        assert!(step.keys_down.is_empty(), "step {i}");
        assert!(step.keys_up.is_empty(), "step {i}");
    }
}

#[test]
fn button_without_ps_goes_to_the_game() {
    let steps = run(standard(), &[X, X, 0]);
    for (i, step) in steps.iter().enumerate() {
        assert_eq!(step.withhold & X, 0, "step {i}");
        assert!(step.keys_down.is_empty(), "step {i}");
        assert!(step.keys_up.is_empty(), "step {i}");
        assert!(!step.first_person, "step {i}");
    }
}

#[test]
fn ps_with_an_unassigned_button_fires_nothing() {
    let steps = run(standard(), &[PS, PS | A, PS | A, PS, 0]);
    for (i, step) in steps.iter().enumerate() {
        assert_eq!(step.withhold & A, 0, "step {i}");
        assert!(step.keys_down.is_empty(), "step {i}");
        assert!(step.keys_up.is_empty(), "step {i}");
        assert!(!step.first_person, "step {i}");
    }
}

#[test]
fn ps_circle_holds_first_person_while_circle_is_held() {
    let steps = run(standard(), &[PS, PS | B, PS | B, B, PS, 0]);
    assert!(!steps[0].first_person);
    for (i, step) in steps[1..4].iter().enumerate() {
        assert!(step.first_person, "step {}", i + 1);
        assert_ne!(step.withhold & B, 0, "step {}", i + 1);
    }
    assert!(!steps[4].first_person);
    assert!(!steps[5].first_person);
    assert_eq!(steps[4].withhold & B, 0);
}

#[test]
fn mute_alone_holds_first_person_while_held() {
    let steps = run(standard(), &[MUTE, MUTE, 0, 0]);
    assert!(steps[0].first_person);
    assert!(steps[1].first_person);
    assert!(!steps[2].first_person);
    assert!(!steps[3].first_person);
}

#[test]
fn two_shortcuts_each_release_with_their_own_button() {
    let mut config = standard();
    config.shortcuts.push(shortcut(Y, true, Action::Key(F4), "Map"));
    let steps = run(config, &[PS, PS | X, PS | X | Y, PS | X | Y, PS | Y, PS, 0]);

    assert_eq!(steps[1].keys_down, vec![F3]);
    assert_eq!(steps[2].keys_down, vec![F4]);
    assert!(steps[2].keys_up.is_empty());
    assert_ne!(steps[2].withhold & (X | Y), 0);
    assert_eq!(steps[2].withhold & (X | Y), X | Y);

    assert!(steps[3].keys_down.is_empty() && steps[3].keys_up.is_empty());

    assert_eq!(steps[4].keys_up, vec![F3]);
    assert!(steps[4].keys_down.is_empty());
    assert_eq!(steps[4].withhold & X, 0);
    assert_ne!(steps[4].withhold & Y, 0);

    assert_eq!(steps[5].keys_up, vec![F4]);
    assert_eq!(steps[5].withhold & Y, 0);

    assert!(steps[6].keys_up.is_empty() && steps[6].keys_down.is_empty());
}

#[test]
fn same_inputs_give_same_steps() {
    let inputs = [
        0, PS, PS | X, PS | X | B, X | B, B, MUTE, MUTE | PS, PS | Y, 0, X, X | PS, PS, PS | MENU, 0,
    ];
    assert_eq!(run(standard(), &inputs), run(standard(), &inputs));
    assert_eq!(run(defaults(), &inputs), run(defaults(), &inputs));
}

#[test]
fn releasing_everything_at_once_lifts_the_key_once() {
    let steps = run(standard(), &[PS, PS | X, PS | X, 0, 0]);
    assert_eq!(steps[1].keys_down, vec![F3]);
    assert_eq!(steps[3].keys_up, vec![F3]);
    assert!(steps[4].keys_up.is_empty());
}

#[test]
fn keys_never_go_up_without_having_gone_down() {
    let mut config = standard();
    config.shortcuts.push(shortcut(Y, true, Action::Key(F4), "Map"));
    let inputs = [
        X, X | PS, PS, PS | X, PS | X | Y, X | Y, Y, 0, PS | X, 0, PS, PS | Y, PS | Y | X, PS | X,
        X, 0, MUTE | PS | X, MUTE, 0, PS | X | Y, 0,
    ];
    let mut down: Vec<u8> = Vec::new();
    for (i, step) in run(config, &inputs).iter().enumerate() {
        for key in &step.keys_up {
            let at = down
                .iter()
                .position(|k| k == key)
                .unwrap_or_else(|| panic!("step {i}: {key:#x} up without being down"));
            down.remove(at);
        }
        for &key in &step.keys_down {
            assert!(!down.contains(&key), "step {i}: {key:#x} down twice");
            down.push(key);
        }
    }
    assert!(down.is_empty(), "keys left down after releasing everything: {down:?}");
}
