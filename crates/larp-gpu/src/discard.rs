use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ID3D12Resource,
};

/// `LARP_DISCARD_RESOURCE=1` (default OFF): the title's `DiscardResource` (list method 0x1b8)
/// reaches the host for whole render target textures whose host copy has memory of its own
/// (the console's region layout is unproven, so a region must name every subresource); every
/// other discard is dropped, as with the flag off, and counted.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_DISCARD_RESOURCE");
        if on {
            tracing::info!("LARP_DISCARD_RESOURCE: on (render targets with host memory of their own only)");
        }
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Refusal {
    NoHostCopy,
    NotTexture,
    NotRenderTarget,
    Depth,
    Shared,
    ComputeList,
    Rects,
    Range,
}

const REFUSALS: usize = Refusal::Range as usize + 1;

/// What the title's discard names, as the host has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) host_copy: bool,
    pub(crate) texture: bool,
    pub(crate) render_target: bool,
    pub(crate) depth: bool,
    pub(crate) shared: bool,
    pub(crate) compute_list: bool,
    pub(crate) rects: u32,
    pub(crate) first: u32,
    pub(crate) count: u32,
    pub(crate) subresources: u32,
}

impl Target {
    /// Why the discard must not reach the host, or none when it may.
    pub(crate) fn refusal(&self) -> Option<Refusal> {
        let whole = self.first == 0 && self.count == self.subresources && self.count > 0;
        [
            (!self.host_copy, Refusal::NoHostCopy),
            (!self.texture, Refusal::NotTexture),
            (!self.render_target, Refusal::NotRenderTarget),
            (self.depth, Refusal::Depth),
            (self.shared, Refusal::Shared),
            (self.compute_list, Refusal::ComputeList),
            (self.rects != 0, Refusal::Rects),
            (!whole, Refusal::Range),
        ]
        .into_iter()
        .find_map(|(refused, why)| refused.then_some(why))
    }
}

/// The title's `D3D12_DISCARD_REGION`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    pub(crate) rects: u32,
    pub(crate) rect_list: *const std::ffi::c_void,
    pub(crate) first: u32,
    pub(crate) count: u32,
}

const _: () = assert!(size_of::<Region>() == 24);

/// The subresources a discard may name on a host texture of `dimension` with `mips` levels and
/// `depth_or_array` depth or slices, one plane each (depth, with its stencil plane, is refused).
pub(crate) fn subresources(dimension: i32, mips: u16, depth_or_array: u16) -> u32 {
    let slices = if dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D.0 { 1 } else { u32::from(depth_or_array) };
    u32::from(mips) * slices
}

/// The host side of [`Target`] for host texture `texture`.
pub(crate) fn host_target(texture: &ID3D12Resource, shared: bool, compute_list: bool, region: Option<&Region>) -> Target {
    let d = unsafe { texture.GetDesc() };
    let flags = d.Flags.0;
    let subresources = subresources(d.Dimension.0, d.MipLevels, d.DepthOrArraySize);
    let (rects, first, count) = region.map_or((0, 0, subresources), |r| (r.rects, r.first, r.count));
    Target {
        host_copy: true,
        texture: d.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER,
        render_target: flags & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 != 0,
        depth: flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 != 0,
        shared: shared || crate::poolheap::pooled(texture),
        compute_list,
        rects,
        first,
        count,
        subresources,
    }
}

static FORWARDED: AtomicU64 = AtomicU64::new(0);
static REFUSED: [AtomicU64; REFUSALS] = [const { AtomicU64::new(0) }; REFUSALS];

/// Counts a discard forwarded (`None`) or refused, saying the totals when its count reaches a
/// power of two.
pub(crate) fn noted(outcome: Option<Refusal>) {
    let n = match outcome {
        None => FORWARDED.fetch_add(1, Relaxed),
        Some(why) => REFUSED[why as usize].fetch_add(1, Relaxed),
    } + 1;
    if n.is_power_of_two() {
        tracing::info!(refused = ?outcome, totals = ?counts(), "LARP_DISCARD_RESOURCE: forwarded, then refused by reason");
    }
}

/// Discards forwarded, then refused by [`Refusal`].
pub(crate) fn counts() -> (u64, [u64; REFUSALS]) {
    (FORWARDED.load(Relaxed), REFUSED.each_ref().map(|c| c.load(Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE_TARGET: Target = Target {
        host_copy: true,
        texture: true,
        render_target: true,
        depth: false,
        shared: false,
        compute_list: false,
        rects: 0,
        first: 0,
        count: 4,
        subresources: 4,
    };

    #[test]
    fn a_whole_render_target_with_memory_of_its_own_is_forwarded() {
        assert_eq!(WHOLE_TARGET.refusal(), None);
    }

    #[test]
    fn everything_else_is_refused_by_its_reason() {
        let cases = [
            (Target { host_copy: false, ..WHOLE_TARGET }, Refusal::NoHostCopy),
            (Target { texture: false, ..WHOLE_TARGET }, Refusal::NotTexture),
            (Target { render_target: false, ..WHOLE_TARGET }, Refusal::NotRenderTarget),
            (Target { depth: true, ..WHOLE_TARGET }, Refusal::Depth),
            (Target { shared: true, ..WHOLE_TARGET }, Refusal::Shared),
            (Target { compute_list: true, ..WHOLE_TARGET }, Refusal::ComputeList),
            (Target { rects: 1, ..WHOLE_TARGET }, Refusal::Rects),
            (Target { count: 0, ..WHOLE_TARGET }, Refusal::Range),
            (Target { first: 4, count: 1, ..WHOLE_TARGET }, Refusal::Range),
            (Target { first: 3, count: 1, ..WHOLE_TARGET }, Refusal::Range),
            (Target { first: 0, count: 3, ..WHOLE_TARGET }, Refusal::Range),
            (Target { first: 0, count: 0, subresources: 0, ..WHOLE_TARGET }, Refusal::Range),
            (Target { first: 2, count: 3, ..WHOLE_TARGET }, Refusal::Range),
            (Target { first: u32::MAX, count: 2, ..WHOLE_TARGET }, Refusal::Range),
        ];
        for (target, why) in cases {
            assert_eq!(target.refusal(), Some(why), "{target:?}");
        }
    }

    #[test]
    fn a_depth_render_target_twin_is_refused_as_depth() {
        assert_eq!(Target { depth: true, render_target: true, ..WHOLE_TARGET }.refusal(), Some(Refusal::Depth));
    }

    #[test]
    fn subresources_count_mips_and_array_slices_but_not_volume_depth() {
        assert_eq!(subresources(windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D.0, 3, 6), 18);
        assert_eq!(subresources(D3D12_RESOURCE_DIMENSION_TEXTURE3D.0, 4, 32), 4);
        assert_eq!(subresources(windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE1D.0, 1, 2), 2);
    }

    #[test]
    fn the_region_has_the_d3d12_layout() {
        assert_eq!(std::mem::offset_of!(Region, rect_list), 8);
        assert_eq!(std::mem::offset_of!(Region, first), 16);
        assert_eq!(std::mem::offset_of!(Region, count), 20);
    }
}
