use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::object::{E_INVALIDARG, HRESULT, S_OK};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS6, D3D12_SHADING_RATE, D3D12_SHADING_RATE_COMBINER,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList5, ID3D12Resource,
};
use windows::core::Interface;

pub(crate) const OPTIONS6_QUERY: u32 = 30;
const OPTIONS6_WORDS: usize = 5;
const R8_UINT: u32 = 62;
const RATE_1X1: u32 = 0;
const RATE_2X2: u32 = 0x5;
const MAX_COMBINER: u32 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HostCaps {
    pub(crate) additional_rates: bool,
    pub(crate) per_primitive_with_viewports: bool,
    pub(crate) tier: u32,
    pub(crate) tile: u32,
}

impl HostCaps {
    pub(crate) fn image_tier(self) -> bool {
        self.tier >= 2 && self.tile > 0
    }
}

/// `LARP_VRS_16X16=1` (default OFF): answers the title's `D3D12_OPTIONS6` query from the host
/// and forwards its shading rate, combiners and rate image to `DIRECT` host lists.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_VRS_16X16");
        if on {
            tracing::info!(caps = ?host_caps(), "LARP_VRS_16X16: on (OPTIONS6 answered from the host; shading rate, combiners and rate image forwarded)");
        }
        on
    })
}

/// The host device's variable rate shading support, read once there is a host device (none
/// before).
pub(crate) fn host_caps() -> HostCaps {
    static CAPS: OnceLock<HostCaps> = OnceLock::new();
    if let Some(&caps) = CAPS.get() {
        return caps;
    }
    let Some(host) = crate::host::host() else { return HostCaps::default() };
    *CAPS.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        if asked.is_err() {
            return HostCaps::default();
        }
        HostCaps {
            additional_rates: o.AdditionalShadingRatesSupported.as_bool(),
            per_primitive_with_viewports: o.PerPrimitiveShadingRateSupportedWithViewportIndexing.as_bool(),
            tier: o.VariableShadingRateTier.0 as u32,
            tile: o.ShadingRateImageTileSize,
        }
    })
}

/// The title's `D3D12_OPTIONS6` answer for host `caps`: the host's support, background processing off.
pub(crate) fn options6_answer(caps: HostCaps) -> [u32; OPTIONS6_WORDS] {
    [
        u32::from(caps.additional_rates),
        u32::from(caps.per_primitive_with_viewports),
        caps.tier,
        if caps.image_tier() { caps.tile } else { 0 },
        0,
    ]
}

/// Writes [`options6_answer`] into the title's query of `size` bytes at `data`.
pub(crate) fn answer_options6(data: *mut std::ffi::c_void, size: u32) -> HRESULT {
    if data.is_null() || size as usize != size_of::<[u32; OPTIONS6_WORDS]>() {
        tracing::warn!(size, "LARP_VRS_16X16: an OPTIONS6 query of another size; refused");
        return E_INVALIDARG;
    }
    let answer = options6_answer(host_caps());
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(?answer, "LARP_VRS_16X16: the title asked D3D12_OPTIONS6"));
    unsafe { data.cast::<[u32; OPTIONS6_WORDS]>().write_unaligned(answer) };
    S_OK
}

/// The host rate for title rate `rate`: the 2x4, 4x2 and 4x4 rates fall to 2x2 without the
/// host's additional rates; a value D3D12 does not define is none.
pub(crate) fn host_rate(rate: u32, caps: HostCaps) -> Option<u32> {
    match rate {
        0x0 | 0x1 | 0x4 | 0x5 => Some(rate),
        0x6 | 0x9 | 0xa if caps.additional_rates => Some(rate),
        0x6 | 0x9 | 0xa => Some(RATE_2X2),
        _ => None,
    }
}

/// The title's combiners when both are D3D12 combiners, else none.
pub(crate) fn host_combiners(combiners: [u32; 2]) -> Option<[u32; 2]> {
    combiners.iter().all(|&c| c <= MAX_COMBINER).then_some(combiners)
}

/// Whether a rate image of `format` and `width` x `height` texels is laid out for host tiles
/// of `tile` pixels over a render target of `extent` pixels.
pub(crate) fn image_fits(format: u32, width: u64, height: u32, extent: Option<(f32, f32)>, tile: u32) -> bool {
    let Some((x, y)) = extent else { return false };
    if format != R8_UINT || tile == 0 || !(x > 0.0 && y > 0.0) {
        return false;
    }
    let tiles = |pixels: f32| (pixels / tile as f32).ceil() as u64;
    width == tiles(x) && u64::from(height) == tiles(y)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) rate: u32,
    pub(crate) combiners: Option<[u32; 2]>,
    pub(crate) image: usize,
}

/// The title's shading rate state on one of its lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shading {
    rate: u32,
    combiners: [u32; 2],
    image: usize,
    neutral_owed: bool,
}

impl Shading {
    pub(crate) fn set_rate(&mut self, rate: u32, combiners: Option<[u32; 2]>) {
        self.rate = rate;
        self.combiners = combiners.unwrap_or_default();
        self.neutral_owed |= !self.active();
    }

    pub(crate) fn set_image(&mut self, image: usize) {
        self.image = image;
        self.neutral_owed |= !self.active();
    }

    /// Anything other than full-rate shading with no image.
    pub(crate) fn active(&self) -> bool {
        self.rate != RATE_1X1 || self.combiners != [0, 0] || self.image != 0
    }

    /// What a draw sets on its host list now: the title's state while it is active, full rate
    /// once after it ends, nothing otherwise (and nothing on a host without shading rates).
    pub(crate) fn take_plan(&mut self, caps: HostCaps) -> Option<Plan> {
        if caps.tier == 0 {
            return None;
        }
        if !self.active() {
            return std::mem::take(&mut self.neutral_owed).then(Plan::default);
        }
        self.neutral_owed = false;
        let image_tier = caps.image_tier();
        Some(Plan {
            rate: host_rate(self.rate, caps).unwrap_or(RATE_1X1),
            combiners: image_tier.then(|| host_combiners(self.combiners).unwrap_or_default()),
            image: if image_tier { self.image } else { 0 },
        })
    }
}

const N_RATES: usize = 0;
const N_IMAGES: usize = 1;
const N_X: usize = 2;
const N_APPLIED: usize = 3;
const N_IMAGE_BOUND: usize = 4;
const N_IMAGE_REFUSED: usize = 5;
const N_NEUTRAL: usize = 6;
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn count(which: usize) {
    let n = COUNTS[which].fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(
            "LARP_VRS_16X16: rates {} images {} console 0x400 {}; draws set {} back to full rate {}; images bound {} refused {}",
            COUNTS[N_RATES].load(Relaxed),
            COUNTS[N_IMAGES].load(Relaxed),
            COUNTS[N_X].load(Relaxed),
            COUNTS[N_APPLIED].load(Relaxed),
            COUNTS[N_NEUTRAL].load(Relaxed),
            COUNTS[N_IMAGE_BOUND].load(Relaxed),
            COUNTS[N_IMAGE_REFUSED].load(Relaxed),
        );
    }
}

pub(crate) fn noted_rate(rate: u32, combiners: Option<[u32; 2]>) {
    count(N_RATES);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(rate, ?combiners, caps = ?host_caps(), "LARP_VRS_16X16: the title set a shading rate"));
}

pub(crate) fn noted_image(image: usize) {
    count(N_IMAGES);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(image = format_args!("{image:#x}"), "LARP_VRS_16X16: the title set a shading rate image"));
}

/// The console's own rate call (list method 0x400, a small struct of a 1 and swizzled rates):
/// no D3D12 equivalent is known, so it is counted and dropped unread.
pub(crate) fn noted_x() {
    count(N_X);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!("LARP_VRS_16X16: the console rate call 0x400 (dropped)"));
}

/// Sets `plan` on `list`, with `image` the host rate image that fits (none binds no image).
pub(crate) fn apply(list5: &ID3D12GraphicsCommandList5, plan: Plan, image: Option<&ID3D12Resource>, caps: HostCaps) {
    count(if plan == Plan::default() { N_NEUTRAL } else { N_APPLIED });
    if plan.image != 0 {
        count(if image.is_some() { N_IMAGE_BOUND } else { N_IMAGE_REFUSED });
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(bound = image.is_some(), tile = caps.tile, "LARP_VRS_16X16: first rate image use"));
    }
    let combiners = plan.combiners.map(|c| c.map(|v| D3D12_SHADING_RATE_COMBINER(v as i32)));
    unsafe {
        list5.RSSetShadingRate(D3D12_SHADING_RATE(plan.rate as i32), combiners.as_ref().map(|c| c.as_ptr()));
        if caps.image_tier() {
            list5.RSSetShadingRateImage(image);
        }
    }
}

/// Puts `list` back to full-rate shading with no image before a pass of the layer's own.
pub(crate) fn neutral(list: &ID3D12GraphicsCommandList) {
    if !enabled() {
        return;
    }
    let caps = host_caps();
    if caps.tier == 0 {
        return;
    }
    if let Ok(list5) = list.cast::<ID3D12GraphicsCommandList5>() {
        apply(&list5, Plan::default(), None, caps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIER2_16: HostCaps = HostCaps { additional_rates: true, per_primitive_with_viewports: true, tier: 2, tile: 16 };
    const TIER2_8_NO_EXTRA: HostCaps = HostCaps { additional_rates: false, per_primitive_with_viewports: false, tier: 2, tile: 8 };
    const TIER1: HostCaps = HostCaps { additional_rates: true, per_primitive_with_viewports: false, tier: 1, tile: 0 };

    #[test]
    fn options6_reports_the_host_tile_and_tier() {
        assert_eq!(options6_answer(TIER2_16), [1, 1, 2, 16, 0]);
        assert_eq!(options6_answer(TIER2_8_NO_EXTRA), [0, 0, 2, 8, 0]);
        assert_eq!(options6_answer(TIER1), [1, 0, 1, 0, 0]);
        assert_eq!(options6_answer(HostCaps::default()), [0; 5]);
        assert_eq!(size_of::<[u32; OPTIONS6_WORDS]>(), size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS6>());
    }

    #[test]
    fn answer_options6_refuses_another_size_and_null() {
        let mut words = [7u32; 6];
        assert_eq!(answer_options6(words.as_mut_ptr().cast(), 24), E_INVALIDARG);
        assert_eq!(answer_options6(words.as_mut_ptr().cast(), 16), E_INVALIDARG);
        assert_eq!(answer_options6(std::ptr::null_mut(), 20), E_INVALIDARG);
        assert_eq!(words, [7; 6]);
    }

    #[test]
    fn rates_map_onto_the_host() {
        for r in [0x0, 0x1, 0x4, 0x5] {
            assert_eq!(host_rate(r, TIER2_8_NO_EXTRA), Some(r));
        }
        for r in [0x6, 0x9, 0xa] {
            assert_eq!(host_rate(r, TIER2_16), Some(r));
            assert_eq!(host_rate(r, TIER2_8_NO_EXTRA), Some(RATE_2X2));
        }
        for r in [0x2, 0x3, 0x7, 0x8, 0xb, 0x10, u32::MAX] {
            assert_eq!(host_rate(r, TIER2_16), None);
        }
    }

    #[test]
    fn combiners_above_sum_are_refused() {
        assert_eq!(host_combiners([0, 1]), Some([0, 1]));
        assert_eq!(host_combiners([4, 4]), Some([4, 4]));
        assert_eq!(host_combiners([5, 0]), None);
        assert_eq!(host_combiners([0, 9]), None);
    }

    #[test]
    fn a_rate_image_binds_only_when_laid_out_for_the_host_tile() {
        let render = Some((1920.0, 1088.0));
        assert!(image_fits(R8_UINT, 120, 68, render, 16));
        assert!(image_fits(R8_UINT, 240, 136, render, 8));
        assert!(!image_fits(R8_UINT, 240, 136, render, 16));
        assert!(!image_fits(R8_UINT, 120, 68, render, 8));
        assert!(!image_fits(R8_UINT, 121, 68, render, 16));
        assert!(!image_fits(R8_UINT, 120, 69, render, 16));
        assert!(!image_fits(61, 120, 68, render, 16));
        assert!(!image_fits(R8_UINT, 120, 68, None, 16));
        assert!(!image_fits(R8_UINT, 120, 68, render, 0));
        assert!(!image_fits(R8_UINT, 0, 0, Some((0.0, 0.0)), 16));
        assert!(image_fits(R8_UINT, 240, 135, Some((3840.0, 2160.0)), 16));
    }

    #[test]
    fn untouched_state_sets_nothing() {
        let mut s = Shading::default();
        assert!(!s.active());
        assert_eq!(s.take_plan(TIER2_16), None);
    }

    #[test]
    fn active_state_is_set_at_every_draw_and_full_rate_owed_once_after() {
        let mut s = Shading::default();
        s.set_rate(0x5, Some([0, 1]));
        s.set_image(0x1234);
        let plan = Plan { rate: 0x5, combiners: Some([0, 1]), image: 0x1234 };
        assert_eq!(s.take_plan(TIER2_16), Some(plan));
        assert_eq!(s.take_plan(TIER2_16), Some(plan));
        s.set_image(0);
        s.set_rate(0, Some([0, 0]));
        assert_eq!(s.take_plan(TIER2_16), Some(Plan::default()));
        assert_eq!(s.take_plan(TIER2_16), None);
    }

    #[test]
    fn a_title_reset_to_full_rate_never_set_before_owes_one_neutral() {
        let mut s = Shading::default();
        s.set_rate(0, None);
        assert_eq!(s.take_plan(TIER2_16), Some(Plan::default()));
        assert_eq!(s.take_plan(TIER2_16), None);
    }

    #[test]
    fn tier_one_hosts_get_the_rate_without_combiners_or_image() {
        let mut s = Shading::default();
        s.set_rate(0xa, Some([0, 1]));
        s.set_image(0x55);
        assert_eq!(s.take_plan(TIER1), Some(Plan { rate: 0xa, combiners: None, image: 0 }));
    }

    #[test]
    fn hosts_without_shading_rates_get_nothing() {
        let mut s = Shading::default();
        s.set_rate(0x5, Some([0, 1]));
        assert_eq!(s.take_plan(HostCaps::default()), None);
    }

    #[test]
    fn bad_title_values_fall_back_to_full_rate_and_passthrough() {
        let mut s = Shading::default();
        s.set_rate(0x7, Some([0, 7]));
        assert_eq!(s.take_plan(TIER2_16), Some(Plan { rate: RATE_1X1, combiners: Some([0, 0]), image: 0 }));
    }
}
