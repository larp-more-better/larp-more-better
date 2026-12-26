//! Standalone hardware-free host test for the actual native feel adapter and
//! shared legacy effect rules. This does not load a runtime or title image.
//! Run from the repository root with `rustc --edition=2024 --test`.
#![allow(dead_code)]

#[path = "../../crates/larp-hle/src/modules/gameinput/feel_native.rs"]
mod feel_native;
#[path = "../../crates/larp-hle/src/modules/gameinput/feel_rules.rs"]
mod feel_rules;

mod playstation {
    #[derive(PartialEq, Eq)]
    pub enum Mode {
        Off,
        On,
    }
    pub fn mode() -> Mode {
        Mode::On
    }
    pub fn dualsense_present() -> bool {
        false
    }
    pub fn connected() -> bool {
        false
    }
}
mod script {
    pub fn physical_input_locked() -> bool {
        false
    }
}
mod haptics {
    pub fn yields_to_mod() -> bool {
        false
    }
}
mod feel {
    pub const FIND: usize = 0x83ca40;
    pub const SUBMIT: usize = 0x112d9d0;
    pub const SHAKE_MANAGER: usize = 0xab778d0;
}

#[cfg(windows)]
#[test]
fn no_real_dualsense_means_no_startup_binding() {
    assert!(!feel_native::requested_at_startup());
}
