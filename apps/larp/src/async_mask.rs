//! Default-off `W5-ASYNC-MASK` installer (`LARP_OPT_ACTIVE=W5-ASYNC-MASK=1`).
//! Always consults the toggle at startup so `toggles_on_not_consulted` stays empty.

use larp_game::async_mask::{self as defs, ASYNC_MASK_OPT, AsyncSwitch, Write};
use larp_game::subrender::Site;
use larp_loader::read_bytes;

fn reader(base: usize) -> impl Fn(usize, usize) -> Option<Vec<u8>> {
    move |rva, len| {
        let mut out = vec![0u8; len];
        read_bytes(base.checked_add(rva)?, &mut out).then_some(out)
    }
}

fn apply(base: usize, writes: &[Write]) -> Result<(), String> {
    for (done, w) in writes.iter().enumerate() {
        if let Err(e) = unsafe { larp_loader::patch(base + w.rva, w.old, &w.new) } {
            for back in writes[..done].iter().rev() {
                let _ = unsafe { larp_loader::patch(base + back.rva, &back.new, back.old) };
            }
            return Err(format!("title+{:#x}: {e}", w.rva));
        }
    }
    Ok(())
}

fn place(name: &str, base: usize, checks: &[Site], writes: Vec<Write>) -> Result<usize, String> {
    let writes = defs::verified(reader(base), checks, writes).map_err(|m| {
        format!(
            "{name}: title+{:#x} is not the code it was written for",
            m.rva
        )
    })?;
    apply(base, &writes)?;
    Ok(writes.len())
}

fn apply_async_mask(base: usize) -> Option<u32> {
    let raw = std::env::var(defs::ASYNC_MASK_ENV).ok();
    let allow_extra = defs::allow_extra_asked(std::env::var(defs::ALLOW_EXTRA_ENV).ok().as_deref());
    apply_async_mask_with(base, raw.as_deref(), allow_extra)
}

fn apply_async_mask_with(base: usize, raw: Option<&str>, allow_extra: bool) -> Option<u32> {
    let mask = match defs::parse_mask_with(raw, allow_extra) {
        Ok(mask) => mask,
        Err(e) => {
            tracing::warn!("{ASYNC_MASK_OPT}: off: {e}");
            return None;
        }
    };
    let dropped = defs::parse_mask_with(raw, true).unwrap_or(mask) & defs::EXTRA_MASK & !mask;
    if dropped != 0 {
        tracing::warn!(
            "{ASYNC_MASK_OPT}: {}: bit {dropped:#04x} is outside the title's {:#06x} and dropped; set {}=1 to keep it",
            defs::ASYNC_MASK_ENV,
            defs::STOCK_MASK,
            defs::ALLOW_EXTRA_ENV,
        );
    }
    match defs::async_switch(
        reader(base)(defs::ASYNC_SWITCH.rva, defs::ASYNC_SWITCH.old.len()).as_deref(),
    ) {
        AsyncSwitch::On => {}
        AsyncSwitch::Off => {
            let force_8w = std::env::var(defs::FORCE_8W_ENV)
                .ok()
                .is_some_and(|v| v.trim() == "1");
            if force_8w {
                tracing::warn!(
                    "{ASYNC_MASK_OPT}: REFUSED {}=1 (safety guard): {}",
                    defs::FORCE_8W_ENV,
                    defs::FORCE_8W_SAFETY_REASON,
                );
            } else {
                tracing::warn!(
                    "{ASYNC_MASK_OPT}: off: async compute is already off (more than {} recording threads; RVA {:#x} patched to 0 by subrender); run with LARP_SUBRENDER_WORKERS=5 to use it",
                    defs::MAX_SAFE_ASYNC_WORKERS,
                    defs::ASYNC_SWITCH.rva,
                );
            }
            return None;
        }
        AsyncSwitch::Unknown => {
            tracing::warn!(
                "{ASYNC_MASK_OPT}: off: title+{:#x} is not the code it was written for",
                defs::ASYNC_SWITCH.rva
            );
            return None;
        }
    }
    let (checks, writes) = defs::async_plan_with(mask, allow_extra);
    match place(ASYNC_MASK_OPT, base, &checks, writes) {
        Ok(_) => {
            larp_core::engage::add(larp_core::engage::Engage::W5AsyncMaskPatched);
            tracing::info!(
                "{ASYNC_MASK_OPT}: on, async compute features {:#06x} of the title's {:#06x}, extra {:#04x}",
                mask & defs::STOCK_MASK,
                defs::STOCK_MASK,
                mask & defs::EXTRA_MASK,
            );
            if mask & defs::EXTRA_MASK != 0 {
                tracing::warn!(
                    "{ASYNC_MASK_OPT}: {}=1: scattering transmittance (0x20) asked for on the async queue; the title latches it once at startup (title+0x848_DFF0), so compare compute-queue submits against a run without it",
                    defs::ALLOW_EXTRA_ENV,
                );
            }
            Some(mask)
        }
        Err(e) => {
            tracing::warn!("{ASYNC_MASK_OPT}: off: {e}");
            None
        }
    }
}

pub fn install(blake3_hex: &str, base: usize) -> bool {
    let w5_on = larp_core::opts::enabled(ASYNC_MASK_OPT, false);
    let supported = defs::supports_build(blake3_hex);
    let workers = std::env::var("LARP_SUBRENDER_WORKERS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok());
    if !w5_on {
        if larp_hle::async_mask_log_enabled() {
            if supported && base != 0 {
                let sw = defs::async_switch(
                    reader(base)(defs::ASYNC_SWITCH.rva, defs::ASYNC_SWITCH.old.len()).as_deref(),
                );
                let (switch_on, mask) = match sw {
                    AsyncSwitch::On => (Some(true), Some(defs::STOCK_MASK)),
                    AsyncSwitch::Off => (Some(false), Some(0)),
                    AsyncSwitch::Unknown => (None, None),
                };
                larp_hle::note_async_mask_state(false, switch_on, mask, defs::STOCK_MASK, workers);
            } else {
                larp_hle::note_async_mask_state(false, None, None, defs::STOCK_MASK, workers);
            }
        }
        return false;
    }
    if !supported {
        tracing::warn!("{ASYNC_MASK_OPT}: off: supports build 1.0.2.1 only");
        larp_hle::note_async_mask_state(true, None, None, defs::STOCK_MASK, workers);
        return false;
    }
    let applied = apply_async_mask(base);
    let sw = defs::async_switch(
        reader(base)(defs::ASYNC_SWITCH.rva, defs::ASYNC_SWITCH.old.len()).as_deref(),
    );
    let (switch_on, active_mask) = match (sw, applied) {
        (AsyncSwitch::On, Some(mask)) => (Some(true), Some(mask)),
        (AsyncSwitch::On, None) => (Some(true), Some(defs::STOCK_MASK)),
        (AsyncSwitch::Off, _) => (Some(false), Some(0)),
        (AsyncSwitch::Unknown, _) => (None, None),
    };
    larp_hle::note_async_mask_state(true, switch_on, active_mask, defs::STOCK_MASK, workers);
    applied.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE_LEN: usize = 0x5EB_8000;

    struct Image(Vec<u8>);

    impl Image {
        fn stock() -> Self {
            let mut image = Self(vec![0u8; IMAGE_LEN]);
            let (checks, writes) = defs::async_plan(defs::DEFAULT_MASK);
            for s in checks.into_iter().chain(writes.iter().map(|w| Site { rva: w.rva, old: w.old })) {
                image.0[s.rva..s.rva + s.old.len()].copy_from_slice(s.old);
            }
            image
        }

        fn base(&mut self) -> usize {
            self.0.as_mut_ptr() as usize
        }

        fn at(&self, rva: usize, len: usize) -> &[u8] {
            &self.0[rva..rva + len]
        }

        fn async_off(&mut self) {
            let last = defs::ASYNC_SWITCH.rva + defs::ASYNC_SWITCH.old.len() - 1;
            self.0[last] = 0;
        }
    }

    #[test]
    fn async_mask_narrows_both_writers_only_while_async_compute_is_on() {
        let mut img = Image::stock();
        img.async_off();
        assert_eq!(apply_async_mask_with(img.base(), None, false), None);
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, defs::ASYNC_INIT_MOV.old.len()), defs::ASYNC_INIT_MOV.old);
        assert_eq!(img.at(defs::ASYNC_OR.rva, defs::ASYNC_OR.old.len()), defs::ASYNC_OR.old);

        let mut img = Image::stock();
        let before_engage = larp_core::engage::snapshot()[larp_core::engage::Engage::W5AsyncMaskPatched as usize];
        assert_eq!(apply_async_mask_with(img.base(), None, false), Some(defs::DEFAULT_MASK));
        let after_engage = larp_core::engage::snapshot()[larp_core::engage::Engage::W5AsyncMaskPatched as usize];
        assert!(after_engage > before_engage);
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, 5), &[0xB8, 0x0C, 0x02, 0x00, 0x00]);
        assert_eq!(img.at(defs::ASYNC_OR.rva, 7), &[0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x00]);
    }

    #[test]
    fn scattering_bit_is_written_only_with_allow_extra() {
        let mut img = Image::stock();
        assert_eq!(apply_async_mask_with(img.base(), Some("0x22C"), false), Some(0x20C));
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, 5), &[0xB8, 0x0C, 0x02, 0x00, 0x00]);

        let mut img = Image::stock();
        assert_eq!(apply_async_mask_with(img.base(), Some("0x22C"), true), Some(0x22C));
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, 5), &[0xB8, 0x2C, 0x02, 0x00, 0x00]);
        assert_eq!(img.at(defs::ASYNC_OR.rva, 7), &[0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x00]);

        let mut img = Image::stock();
        assert_eq!(apply_async_mask_with(img.base(), Some("0x26C"), true), Some(0x26C));
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, 5), &[0xB8, 0x6C, 0x02, 0x00, 0x00]);
        assert_eq!(img.at(defs::ASYNC_OR.rva, 7), &[0x80, 0x0D, 0xC9, 0x1B, 0x80, 0x01, 0x40]);

        let mut img = Image::stock();
        assert_eq!(apply_async_mask_with(img.base(), None, true), Some(defs::DEFAULT_MASK));
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, 5), &[0xB8, 0x0C, 0x02, 0x00, 0x00]);

        let mut img = Image::stock();
        img.async_off();
        assert_eq!(apply_async_mask_with(img.base(), Some("0x22C"), true), None);
        assert_eq!(img.at(defs::ASYNC_INIT_MOV.rva, 5), defs::ASYNC_INIT_MOV.old);
    }

    #[test]
    fn install_consults_toggle_even_when_off_or_unsupported_build() {
        assert!(!install("0000000000000000", 0));
        let snap = larp_core::opts::snapshot();
        let entry = snap.entries.iter().find(|e| e.id == ASYNC_MASK_OPT).expect("W5-ASYNC-MASK consulted");
        assert!(entry.consulted);
    }
}
