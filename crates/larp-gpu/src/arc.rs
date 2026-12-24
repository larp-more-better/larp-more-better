//! What Intel Arc's Windows driver needs of command recording: a list whose command memory
//! passes its first 64 KiB can page-fault, so a long title list goes on in a new host list.
//!
//! The behaviour was found on Arc B580 cards by MaxiMaster3557 and testers (larp #2246);
//! this is an implementation of its own.

use std::sync::OnceLock;

/// The units a draw or dispatch, and a mesh dispatch, take of [`list_cut`]; any other
/// recorded work takes one.
pub(crate) const DRAW_UNITS: u32 = 4;
pub(crate) const MESH_UNITS: u32 = 8;
const CUT: u32 = 256;

fn cut_setting(value: Option<&str>, intel: bool) -> u32 {
    let unset = if intel { CUT } else { 0 };
    value.map_or(unset, |v| v.trim().parse().unwrap_or(unset))
}

/// `LARP_LIST_CUT`: the units after which a title list goes on in a new host list; 0, never.
/// 256 on Intel, 0 elsewhere.
pub(crate) fn list_cut() -> u32 {
    static UNITS: OnceLock<u32> = OnceLock::new();
    *UNITS.get_or_init(|| {
        cut_setting(std::env::var("LARP_LIST_CUT").ok().as_deref(), larp_shader::emit::host_is_intel())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_intel_cuts_by_default_and_the_switch_overrides() {
        assert_eq!((cut_setting(None, true), cut_setting(None, false)), (256, 0));
        assert_eq!((cut_setting(Some("0"), true), cut_setting(Some(" 64 "), false)), (0, 64));
        assert_eq!((cut_setting(Some("x"), true), cut_setting(Some("x"), false)), (256, 0));
    }
}
