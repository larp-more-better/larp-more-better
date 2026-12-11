//! Default-off `W5-ASYNC-MASK` knob for build `1.0.2.1`: byte-verified narrowing
//! of the title's async-compute feature mask (`0x76B8FE0` / `0x76B8FE4`).

use crate::subrender::Site;

pub const ASYNC_MASK_OPT: &str = "W5-ASYNC-MASK";
pub const ASYNC_MASK_ENV: &str = "LARP_W5_ASYNC_MASK";
/// Opt-in probe env checked when >5 subrender workers disabled async compute.
/// Audited against 1.0.2.1 binary assumptions: forcing >5 workers with async compute
/// ON is UNSAFE and explicitly refused (see [`MAX_SAFE_ASYNC_WORKERS`] & [`FORCE_8W_SAFETY_REASON`]).
pub const FORCE_8W_ENV: &str = "LARP_ASYNC_MASK_FORCE_8W";

/// Maximum recording-thread count that can safely run with 1.0.2.1 async compute ON:
/// - `0x19F_4F78` (`g_rdev_async_compute_enabled_q`): patched to 0 by `subrender.rs` when workers > 5.
/// - `0x247_0CE4` (`context_slots` free-slot bitmask): 1-byte (8-bit max) mask for recording contexts (`ctx+0x12300`).
pub const MAX_SAFE_ASYNC_WORKERS: usize = 5;
pub const FORCE_8W_SAFETY_REASON: &str = "1.0.2.1 gives each recording context a queue index 0..7 from an 8-bit mask \
     (0x75D_DB7C, set at 0x247_0CE4) and each async context a queue index 5..10 from a 6-bit mask \
     (0x75E_7C15, set to 0x3F at 0x247_1140; base 5 fixed in 0x1C2_B790 and 0x247_53A0), and both index \
     one 11-entry queue stamp table (0x75D_F050); a 6th worker's recording index 5 is the first async \
     index, and a 7th async context finds its mask empty and takes index 4; use LARP_SUBRENDER_WORKERS=5";

/// Asks for wider async-context slots so more than five workers keep async compute; always refused.
pub const EXPAND_SLOTS_ENV: &str = "LARP_ASYNC_EXPAND_SLOTS";
/// Why [`EXPAND_SLOTS_ENV`] is refused on 1.0.2.1.
pub const EXPAND_SLOTS_REFUSED_REASON: &str = "widening the slots means moving the 11-entry queue stamp \
     table at 0x75D_F050 to 16 entries, raising the async base 5 in 0x1C2_B790 and 0x247_53A0 \
     to 8 and the async mask set at 0x247_1140 to 0xFF, and also growing the async queue object's \
     per-queue rings (six of 0x210 bytes from base 5, made in 0x247_A670 and indexed unchecked at \
     0x55A_C350, 0x4FB_0910 and 0x10E_2F7) and the 1..10 compare at 0x4E8_A3EF that keeps a queue \
     index off the fixed per-frame counter slots; async compute stays off above 5 workers";

pub const fn is_safe_async_worker_count(workers: usize) -> bool {
    workers >= 1 && workers <= MAX_SAFE_ASYNC_WORKERS
}

/// The byte the async compute switch must hold with `workers` recording threads: `Some(0)` above
/// [`MAX_SAFE_ASYNC_WORKERS`], whatever [`EXPAND_SLOTS_ENV`] says; `None` leaves the title's.
pub const fn async_switch_for(workers: usize) -> Option<u8> {
    if workers > MAX_SAFE_ASYNC_WORKERS { Some(0) } else { None }
}

fn switched_on(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Whether `raw` (the value of [`EXPAND_SLOTS_ENV`]) asks for the expansion.
pub fn expand_slots_asked(raw: Option<&str>) -> bool {
    switched_on(raw)
}

/// Lets [`ASYNC_MASK_ENV`] turn on [`EXTRA_MASK`] too; unset, its bits are dropped like any other
/// bit outside [`STOCK_MASK`].
pub const ALLOW_EXTRA_ENV: &str = "LARP_W5_ASYNC_ALLOW_EXTRA";

/// The scattering transmittance LUT (0x20): wired for async compute in 1.0.2.1, latched once at
/// startup by 0x15E_3FE8, and left out of the title's own mask.
pub const EXTRA_MASK: u32 = 0x20;

/// Whether `raw` (the value of [`ALLOW_EXTRA_ENV`]) admits [`EXTRA_MASK`].
pub fn allow_extra_asked(raw: Option<&str>) -> bool {
    switched_on(raw)
}

/// The bits [`ASYNC_MASK_ENV`] may turn on.
pub const fn allowed_mask(allow_extra: bool) -> u32 {
    if allow_extra { STOCK_MASK | EXTRA_MASK } else { STOCK_MASK }
}

/// Exact BLAKE3 of the `1.0.2.1` executable.
pub const BLAKE3_1_0_2_1: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

pub fn supports_build(blake3_hex: &str) -> bool {
    blake3_hex == BLAKE3_1_0_2_1
}

/// One write of `new` over the instruction bytes `old` at `rva`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub rva: usize,
    pub old: &'static [u8],
    pub new: Vec<u8>,
}

/// The first site whose bytes are not the ones the knob was written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch {
    pub rva: usize,
}

/// Returns `writes` only when every `check` and every write's `old` bytes
/// read back exactly through `read(rva, len)`; otherwise the first mismatch
/// and nothing to write.
pub fn verified(
    read: impl Fn(usize, usize) -> Option<Vec<u8>>,
    checks: &[Site],
    writes: Vec<Write>,
) -> Result<Vec<Write>, Mismatch> {
    let wanted = checks
        .iter()
        .map(|s| (s.rva, s.old))
        .chain(writes.iter().map(|w| (w.rva, w.old)));
    for (rva, old) in wanted {
        if read(rva, old.len()).as_deref() != Some(old) {
            return Err(Mismatch { rva });
        }
    }
    Ok(writes)
}

/// `mov byte [async_compute_on], 1` in `0x19F4DF0`: async compute on. The
/// recording-thread expansion (`subrender`) writes 0 there.
pub const ASYNC_SWITCH: Site = Site {
    rva: 0x19F_4F78,
    old: &[0xC6, 0x05, 0xDA, 0xE9, 0xF4, 0x08, 0x01],
};

/// `0x1CA31F0`: `mov eax, 0xDE4F; mov [mask 0x76B8FE0], eax; mov [mask
/// 0x76B8FE4], eax; ret`.
pub const ASYNC_INIT_FN: Site = Site {
    rva: 0x1CA_31F0,
    old: &[
        0xB8, 0x4F, 0xDE, 0x00, 0x00, 0x89, 0x05, 0xE5, 0x5D, 0xA1, 0x05, 0x89, 0x05, 0xE3, 0x5D,
        0xA1, 0x05, 0xC3,
    ],
};
pub const ASYNC_INIT_MOV: Site = Site {
    rva: 0x1CA_31F0,
    old: &[0xB8, 0x4F, 0xDE, 0x00, 0x00],
};

/// `0x5EB7410`: `or byte [mask 0x76B8FE0], 0x42; ret`.
pub const ASYNC_OR_FN: Site = Site {
    rva: 0x5EB_7410,
    old: &[0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x42, 0xC3],
};
pub const ASYNC_OR: Site = Site {
    rva: 0x5EB_7410,
    old: &[0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x42],
};

/// `0x2629530`: the mask at `0x76B8FE4` is the one at `0x76B8FE0` while
/// async compute is on, else 0. The third and last writer; compared only.
pub const ASYNC_COPY_FN: Site = Site {
    rva: 0x262_9530,
    old: &[
        0x31, 0xC0, 0x80, 0x3D, 0x20, 0xA4, 0x31, 0x08, 0x00, 0x74, 0x06, 0x8B, 0x05, 0x9F, 0xFA,
        0x08, 0x05, 0x89, 0x05, 0x9D, 0xFA, 0x08, 0x05, 0xC3,
    ],
};

/// The features the title asks async compute for.
pub const STOCK_MASK: u32 = 0xDE4F;
pub const STOCK_OR: u8 = 0x42;
/// Curl/decals (0x4), particles (0x8) and water height (0x200): the async
/// passes that do not stall the graphics queue on their results.
pub const DEFAULT_MASK: u32 = 0x020C;

/// Whether async compute is on at the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncSwitch {
    On,
    Off,
    Unknown,
}

pub fn async_switch(bytes: Option<&[u8]>) -> AsyncSwitch {
    let Some(bytes) = bytes else {
        return AsyncSwitch::Unknown;
    };
    let head = &ASYNC_SWITCH.old[..ASYNC_SWITCH.old.len() - 1];
    match bytes.split_last() {
        Some((1, rest)) if rest == head => AsyncSwitch::On,
        Some((0, rest)) if rest == head => AsyncSwitch::Off,
        _ => AsyncSwitch::Unknown,
    }
}

/// `LARP_W5_ASYNC_MASK`: hex, `0x` optional; unset or empty is
/// [`DEFAULT_MASK`]. Bits the title never asks for are dropped, so the
/// result is always a subset of [`STOCK_MASK`].
pub fn parse_mask(raw: Option<&str>) -> Result<u32, String> {
    parse_mask_with(raw, false)
}

/// [`parse_mask`], keeping [`EXTRA_MASK`] as well when `allow_extra`.
pub fn parse_mask_with(raw: Option<&str>, allow_extra: bool) -> Result<u32, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
        return Ok(DEFAULT_MASK);
    };
    let digits = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    u32::from_str_radix(digits, 16)
        .map(|m| m & allowed_mask(allow_extra))
        .map_err(|_| format!("{ASYNC_MASK_ENV}=`{raw}` is not a hex mask"))
}

/// W5-ASYNC-MASK: the two writers of the feature mask, narrowed to `mask`.
pub fn async_plan(mask: u32) -> (Vec<Site>, Vec<Write>) {
    async_plan_with(mask, false)
}

/// [`async_plan`], keeping [`EXTRA_MASK`] in the initial mask as well when `allow_extra`.
pub fn async_plan_with(mask: u32, allow_extra: bool) -> (Vec<Site>, Vec<Write>) {
    let mask = mask & allowed_mask(allow_extra);
    let mut init = vec![0xB8];
    init.extend_from_slice(&mask.to_le_bytes());
    let mut or = ASYNC_OR.old.to_vec();
    *or.last_mut().expect("seven bytes") = STOCK_OR & mask as u8;
    let checks = vec![ASYNC_SWITCH, ASYNC_INIT_FN, ASYNC_OR_FN, ASYNC_COPY_FN];
    let writes = vec![
        Write {
            rva: ASYNC_INIT_MOV.rva,
            old: ASYNC_INIT_MOV.old,
            new: init,
        },
        Write {
            rva: ASYNC_OR.rva,
            old: ASYNC_OR.old,
            new: or,
        },
    ];
    (checks, writes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rip_target(rva: usize, bytes: &[u8], at: usize) -> Option<usize> {
        let disp = i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
        (rva + bytes.len()).checked_add_signed(disp as isize)
    }

    struct Image(Vec<u8>);

    impl Image {
        fn with(sites: &[Site]) -> Self {
            let max = sites.iter().map(|s| s.rva + s.old.len()).max().unwrap_or(0);
            let mut bytes = vec![0u8; max];
            for s in sites {
                bytes[s.rva..s.rva + s.old.len()].copy_from_slice(s.old);
            }
            Self(bytes)
        }

        fn read(&self, rva: usize, len: usize) -> Option<Vec<u8>> {
            self.0.get(rva..rva + len).map(ToOwned::to_owned)
        }
    }

    #[test]
    fn async_mask_only_narrows_the_titles_mask() {
        let (checks, writes) = async_plan(DEFAULT_MASK);
        let mut all = checks.clone();
        for w in &writes {
            all.push(Site { rva: w.rva, old: w.old });
        }
        let image = Image::with(&all);
        let writes = verified(|r, l| image.read(r, l), &checks, writes).unwrap();
        assert_eq!(writes[0].new, vec![0xB8, 0x0C, 0x02, 0x00, 0x00]);
        assert_eq!(
            writes[1].new,
            vec![0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x00]
        );
        let (_, writes) = async_plan(STOCK_MASK);
        assert_eq!(writes[0].new, ASYNC_INIT_MOV.old);
        assert_eq!(writes[1].new, ASYNC_OR.old);
        for mask in [0u32, 1, 0x42, 0x20C, 0xFFFF_FFFF, 0x1_0000, 0x21] {
            let (_, writes) = async_plan(mask);
            let init = u32::from_le_bytes(writes[0].new[1..5].try_into().unwrap());
            let or = writes[1].new[6];
            assert_eq!(init & !STOCK_MASK, 0);
            assert_eq!(init, init & mask);
            assert_eq!(or & !STOCK_OR, 0);
            assert_eq!(u32::from(or) & !mask, 0);
        }
        assert_eq!(
            rip_target(0x1CA_31F5, &ASYNC_INIT_FN.old[5..11], 2),
            Some(0x76B_8FE0)
        );
        assert_eq!(
            rip_target(0x1CA_31FB, &ASYNC_INIT_FN.old[11..17], 2),
            Some(0x76B_8FE4)
        );
        assert_eq!(rip_target(ASYNC_OR.rva, ASYNC_OR.old, 2), Some(0x76B_8FE0));
    }

    #[test]
    fn async_mask_parsing_fails_closed_and_drops_unknown_bits() {
        assert_eq!(parse_mask(None), Ok(DEFAULT_MASK));
        assert_eq!(parse_mask(Some("  ")), Ok(DEFAULT_MASK));
        assert_eq!(parse_mask(Some("0x20c")), Ok(0x20C));
        assert_eq!(parse_mask(Some("DE4F")), Ok(STOCK_MASK));
        assert_eq!(parse_mask(Some("0xFFFFFFFF")), Ok(STOCK_MASK));
        assert_eq!(parse_mask(Some("0x30")), Ok(0));
        assert_eq!(parse_mask(Some("0x25")), Ok(0x05));
        assert_eq!(parse_mask(Some("0")), Ok(0));
        for bad in ["0x", "zz", "0x1_0", "-1", "0x1FFFFFFFF", "12 34"] {
            assert!(parse_mask(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn extra_bit_needs_its_own_switch_and_never_widens_past_it() {
        assert_eq!(EXTRA_MASK & STOCK_MASK, 0);
        assert_eq!(allowed_mask(false), STOCK_MASK);
        assert_eq!(allowed_mask(true), 0xDE6F);
        assert_eq!(parse_mask_with(Some("0x22C"), false), Ok(0x20C));
        assert_eq!(parse_mask_with(Some("0x22C"), true), Ok(0x22C));
        assert_eq!(parse_mask_with(Some("0x26C"), true), Ok(0x26C));
        assert_eq!(parse_mask_with(Some("0x30"), true), Ok(0x20));
        assert_eq!(parse_mask_with(Some("0xFFFFFFFF"), true), Ok(0xDE6F));
        assert_eq!(parse_mask_with(None, true), Ok(DEFAULT_MASK));
        assert_eq!(parse_mask_with(Some(" "), true), Ok(DEFAULT_MASK));
        assert!(parse_mask_with(Some("zz"), true).is_err());
        for (raw, wide) in [(Some("0x22C"), 0x22C), (Some("0x20C"), 0x20C), (None, DEFAULT_MASK)] {
            assert_eq!(parse_mask(raw), Ok(wide & STOCK_MASK), "{raw:?}");
        }
        for on in ["1", " on ", "TRUE", "yes"] {
            assert!(allow_extra_asked(Some(on)), "{on:?}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("2")] {
            assert!(!allow_extra_asked(off), "{off:?}");
        }
    }

    #[test]
    fn extra_bit_reaches_the_initial_mask_only_when_allowed() {
        let init_of = |writes: &[Write]| u32::from_le_bytes(writes[0].new[1..5].try_into().unwrap());
        let (checks_wide, wide) = async_plan_with(0x22C, true);
        let (checks_narrow, narrow) = async_plan_with(0x22C, false);
        let sites = |c: &[Site]| c.iter().map(|s| (s.rva, s.old)).collect::<Vec<_>>();
        assert_eq!(sites(&checks_wide), sites(&checks_narrow));
        assert_eq!(wide[0].new, vec![0xB8, 0x2C, 0x02, 0x00, 0x00]);
        assert_eq!(wide[1].new, vec![0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x00]);
        assert_eq!(init_of(&narrow), 0x20C);
        assert_eq!(async_plan(0x22C).1, narrow);
        let (_, rt) = async_plan_with(0x26C, true);
        assert_eq!(init_of(&rt), 0x26C);
        assert_eq!(rt[1].new[6], 0x40);
        for mask in [0u32, 0x20, 0x22C, 0xFFFF_FFFF, 0x1_0020, 0x10] {
            for allow in [false, true] {
                let (_, writes) = async_plan_with(mask, allow);
                let init = init_of(&writes);
                assert_eq!(init & !allowed_mask(allow), 0, "{mask:#x} {allow}");
                assert_eq!(init, mask & allowed_mask(allow), "{mask:#x} {allow}");
                assert_eq!(writes[1].new[6] & !STOCK_OR, 0);
                assert_eq!(writes[0].old, ASYNC_INIT_MOV.old);
                assert_eq!(writes[1].old, ASYNC_OR.old);
            }
        }
    }

    #[test]
    fn async_switch_reads_on_off_and_anything_else_as_unknown() {
        let on = ASYNC_SWITCH.old.to_vec();
        let mut off = on.clone();
        *off.last_mut().unwrap() = 0;
        let mut other = on.clone();
        other[2] ^= 1;
        assert_eq!(async_switch(Some(&on)), AsyncSwitch::On);
        assert_eq!(async_switch(Some(&off)), AsyncSwitch::Off);
        assert_eq!(async_switch(Some(&other)), AsyncSwitch::Unknown);
        assert_eq!(async_switch(Some(&on[..6])), AsyncSwitch::Unknown);
        assert_eq!(async_switch(None), AsyncSwitch::Unknown);
    }

    #[test]
    fn any_wrong_byte_writes_nothing() {
        let (checks, writes) = async_plan(DEFAULT_MASK);
        let mut all = checks.clone();
        for w in &writes {
            all.push(Site { rva: w.rva, old: w.old });
        }
        let mut image = Image::with(&all);
        image.0[ASYNC_COPY_FN.rva + 3] ^= 1;
        assert_eq!(
            verified(|r, l| image.read(r, l), &checks, writes),
            Err(Mismatch { rva: ASYNC_COPY_FN.rva })
        );
    }

    #[test]
    fn async_worker_safety_limit_pins_five_workers() {
        assert_eq!(MAX_SAFE_ASYNC_WORKERS, 5);
        assert!(is_safe_async_worker_count(5));
        assert!(!is_safe_async_worker_count(6));
        assert!(!is_safe_async_worker_count(8));
        assert!(!is_safe_async_worker_count(0));
    }

    #[test]
    fn more_than_five_workers_always_switch_async_compute_off() {
        for workers in 1..=MAX_SAFE_ASYNC_WORKERS {
            assert_eq!(async_switch_for(workers), None, "{workers}");
        }
        for workers in MAX_SAFE_ASYNC_WORKERS + 1..=8 {
            assert_eq!(async_switch_for(workers), Some(0), "{workers}");
        }
        assert_eq!(async_switch_for(usize::MAX), Some(0));
    }

    #[test]
    fn expand_slots_is_recognised_and_its_refusal_names_the_blockers() {
        for on in ["1", " 1 ", "on", "TRUE", "yes"] {
            assert!(expand_slots_asked(Some(on)), "{on:?}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("2")] {
            assert!(!expand_slots_asked(off), "{off:?}");
        }
        for rva in [
            "0x75D_F050", "0x1C2_B790", "0x247_53A0", "0x247_1140", "0x247_A670", "0x55A_C350", "0x4FB_0910",
            "0x10E_2F7", "0x4E8_A3EF",
        ] {
            assert!(EXPAND_SLOTS_REFUSED_REASON.contains(rva), "{rva}");
        }
        for resolved in ["0x55A_C3A0", "0x247_8573"] {
            assert!(!EXPAND_SLOTS_REFUSED_REASON.contains(resolved), "{resolved}");
        }
        for rva in ["0x75D_DB7C", "0x247_0CE4", "0x75E_7C15", "0x247_1140", "0x75D_F050"] {
            assert!(FORCE_8W_SAFETY_REASON.contains(rva), "{rva}");
        }
        assert!(!FORCE_8W_SAFETY_REASON.contains("12 global"));
    }
}
