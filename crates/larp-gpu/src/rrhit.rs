//! The reflections' hit distance for DLSS Ray Reconstruction (`DLSSD.SpecularHitDistance`), and for FSR's
//! Ray Regeneration later: how far each reflected ray went, which lets the denoiser move a reflection with
//! its own depth instead of the surface's (less smear) and keep mirror-like ones sharp.
//!
//! The game keeps it for a moment only: when its reflection temporal resolve
//! (`CS_TemporalResolve2_Opaque_FrameStatistics`, `71883e40620a567a`) runs, the view 16 dwords into its
//! second root table is an RGBA16F texture whose active reflection region holds the signed world-space hit
//! distance in red, written by `CS_SpatialFilter(_Std)` and aliased later in the frame. At half resolution
//! (console / GI-High) the active region is the top-left quarter (half the size each way); at full resolution
//! (GI-Ultra) it is the entire texture. [`snapshot`] reads the active reflection dimensions from the
//! resolve's constant buffer (suppressing the optional guide when ambiguous rather than stretching a
//! quarter-frame), copies that exact active region into one of a ring of textures of ours, invalidates any
//! obsolete ring before reallocating on dimension change, and stamps every snapshot with the current frame
//! and a monotonic sequence number so failed captures, missing resolves, or out-of-order recordings never
//! expose a stale guide to `crate::rrdecode`.
//!
//! Ported from rickestrickster/larp v1.3.0-rr-release (GPL-3.0-or-later, `crates/larp-gpu/src/dlssrr.rs`
//! `snapshot_hit_distance`), its camera and specular motion vector parts left out.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

/// The program whose dispatch the snapshot is taken at.
pub(crate) const RESOLVE: &str = "71883e40620a567a";
/// Its hit-distance texture view: the second root table, 16 dwords (+64 bytes) in.
pub(crate) const VIEW: (usize, u64) = (1, 16);
/// Its reflection-dimensions constant buffer view: the first root table, 1032 dwords (+4128 bytes) in.
/// Bytes `0..8` hold `[reflection_width, reflection_height]` as little-endian `f32`.
pub(crate) const REFL_CBV: (usize, u64) = (0, 1032);
/// Size in bytes of one console view descriptor record (`crate::descriptor` view slot stride; >= 12 B read by `read_record::<3>`).
pub(crate) const VIEW_DESCRIPTOR_BYTES: u64 = 32;
/// Snapshots in turn, none written while an earlier frame's decode may read it.
const RING: usize = 4;
/// The snapshots' state between their copies: compute shader read only (legal on both Direct and Compute lists).
pub(crate) const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// A captured hit-distance snapshot paired atomically with its active guide dimensions and
/// a per-slot in-flight lease that prevents ring wrap from overwriting the texture until
/// every producer and consumer command list referencing it has reset.
pub(crate) struct Snapshot {
    pub(crate) texture: ID3D12Resource,
    pub(crate) size: [u32; 2],
    pub(crate) lease: Arc<()>,
}

struct Published {
    index: usize,
    seq: u64,
    frame: u64,
}

struct RingSlot<T> {
    texture: T,
    lease: Arc<()>,
}

struct Ring<T> {
    size: [u32; 2],
    generation: u64,
    next: usize,
    newest: Option<Published>,
    /// Monotonic `(frame, seq)` high-water mark for this ring generation, retained even when
    /// `newest` is cleared on slot reclamation so a stalled older producer cannot publish later.
    last_published: Option<(u64, u64)>,
    slots: Vec<RingSlot<T>>,
}

struct Acquired<T> {
    generation: u64,
    seq: u64,
    index: usize,
    texture: T,
    lease: Arc<()>,
    retired: Vec<T>,
}

enum AcquireStep<T> {
    Ready(Acquired<T>),
    NeedAlloc { generation: u64 },
    BusyOrStale,
}

struct RingState<T> {
    generation: u64,
    seq: u64,
    latest_frame: u64,
    ring: Option<Ring<T>>,
}

impl<T: Clone> RingState<T> {
    const fn new() -> Self {
        Self { generation: 0, seq: 0, latest_frame: 0, ring: None }
    }

    /// Invalidates any published snapshot for `frame` or earlier (ignoring stale older-frame calls)
    /// and bumps the generation so in-flight pre-invalidation recordings cannot publish a stale guide.
    fn invalidate_for_frame(&mut self, frame: u64) {
        if frame < self.latest_frame {
            return;
        }
        self.latest_frame = frame;
        self.generation = self.generation.wrapping_add(1).max(1);
        if let Some(ring) = self.ring.as_mut() {
            ring.newest = None;
            ring.last_published = None;
            ring.generation = self.generation;
        }
    }

    /// Picks the next idle slot (`Arc::strong_count(&slot.lease) == 1`) in the existing ring.
    /// If every slot is still held by an in-flight producer/consumer list, invalidates `frame`
    /// and returns `None` so an active texture is never overwritten.
    fn take_free_slot(&mut self, frame: u64, retired: Vec<T>) -> Option<Acquired<T>> {
        let ring = self.ring.as_mut()?;
        let len = ring.slots.len();
        if len == 0 {
            self.invalidate_for_frame(frame);
            return None;
        }
        for offset in 0..len {
            let index = (ring.next.wrapping_add(offset)) % len;
            if Arc::strong_count(&ring.slots[index].lease) == 1 {
                // Clear publication if reclaiming the currently published slot so a concurrent
                // `rrdecode` cannot lease a texture the new producer is about to overwrite (P1-2).
                if ring.newest.as_ref().is_some_and(|p| p.index == index) {
                    ring.newest = None;
                }
                ring.next = index.wrapping_add(1) % len;
                self.latest_frame = frame;
                self.seq = self.seq.wrapping_add(1).max(1);
                let slot = &ring.slots[index];
                return Some(Acquired {
                    generation: ring.generation,
                    seq: self.seq,
                    index,
                    texture: slot.texture.clone(),
                    lease: Arc::clone(&slot.lease),
                    retired,
                });
            }
        }
        self.invalidate_for_frame(frame);
        None
    }

    /// Fast path under `RINGS`: acquires an idle slot if the current ring already matches `active`,
    /// or invalidates `frame` and requests an out-of-lock allocation when a resize is needed.
    fn try_acquire_existing(&mut self, active: [u32; 2], frame: u64) -> AcquireStep<T> {
        if frame < self.latest_frame {
            return AcquireStep::BusyOrStale;
        }
        if active[0] == 0 || active[1] == 0 {
            self.invalidate_for_frame(frame);
            return AcquireStep::BusyOrStale;
        }
        if self.ring.as_ref().is_none_or(|r| r.size != active) {
            self.invalidate_for_frame(frame);
            return AcquireStep::NeedAlloc { generation: self.generation };
        }
        match self.take_free_slot(frame, Vec::new()) {
            Some(acq) => AcquireStep::Ready(acq),
            None => AcquireStep::BusyOrStale,
        }
    }

    /// Installs a freshly allocated candidate ring (built outside `RINGS`), returning
    /// `(Option<Acquired<T>>, unused_to_drop_outside_lock)` so neither replaced nor discarded
    /// textures are ever dropped while holding the mutex.
    fn install_and_acquire(
        &mut self,
        active: [u32; 2],
        frame: u64,
        expected_generation: u64,
        candidate: Vec<T>,
    ) -> (Option<Acquired<T>>, Vec<T>) {
        // Reject stale out-of-lock resize attempts if ANY same-frame invalidation or newer resize
        // bumped `self.generation` while we allocated outside `RINGS.lock()` (P2-new).
        if self.generation != expected_generation
            || frame < self.latest_frame
            || active[0] == 0
            || active[1] == 0
            || candidate.len() != RING
        {
            return (None, candidate);
        }
        self.generation = self.generation.wrapping_add(1).max(1);
        let slots = candidate
            .into_iter()
            .map(|texture| RingSlot { texture, lease: Arc::new(()) })
            .collect();
        let retired = self
            .ring
            .replace(Ring {
                size: active,
                generation: self.generation,
                next: 0,
                newest: None,
                last_published: None,
                slots,
            })
            .map_or_else(Vec::new, |old| old.slots.into_iter().map(|s| s.texture).collect());
        (self.take_free_slot(frame, retired), Vec::new())
    }

    #[cfg(test)]
    fn acquire(
        &mut self,
        active: [u32; 2],
        frame: u64,
        alloc: impl FnOnce([u32; 2]) -> Option<Vec<T>>,
    ) -> Option<Acquired<T>> {
        match self.try_acquire_existing(active, frame) {
            AcquireStep::Ready(acq) => Some(acq),
            AcquireStep::BusyOrStale => None,
            AcquireStep::NeedAlloc { generation } => {
                let candidate = alloc(active)?;
                let (acq, unused) = self.install_and_acquire(active, frame, generation, candidate);
                drop(unused);
                acq
            }
        }
    }

    /// Publishes slot `index` as newest only if it belongs to the current ring generation,
    /// does not regress the frame epoch, and is strictly newer than any published sequence.
    fn publish(&mut self, generation: u64, seq: u64, index: usize, frame: u64) -> bool {
        if frame < self.latest_frame {
            return false;
        }
        let Some(ring) = self.ring.as_mut() else {
            return false;
        };
        if ring.generation != generation || index >= ring.slots.len() {
            return false;
        }
        if ring.last_published.is_some_and(|(pf, ps)| frame < pf || seq <= ps) {
            return false;
        }
        if ring.newest.as_ref().is_some_and(|p| frame < p.frame || seq <= p.seq) {
            return false;
        }
        self.latest_frame = frame;
        ring.last_published = Some((frame, seq));
        ring.newest = Some(Published { index, seq, frame });
        true
    }

    /// Returns the newest snapshot paired with a live slot lease only when captured for `current_frame`.
    fn newest_for_frame(&self, current_frame: u64) -> Option<(T, [u32; 2], Arc<()>)> {
        let ring = self.ring.as_ref()?;
        let pub_rec = ring.newest.as_ref()?;
        if pub_rec.frame != current_frame {
            return None;
        }
        ring.slots
            .get(pub_rec.index)
            .map(|s| (s.texture.clone(), ring.size, Arc::clone(&s.lease)))
    }
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for RingState<ID3D12Resource> {}

static RINGS: Mutex<RingState<ID3D12Resource>> = Mutex::new(RingState::new());
static FULL_RES_REFL: AtomicBool = AtomicBool::new(false);

/// Updates whether the title's stochastic reflections run at full render resolution
/// (`true` for GI-Ultra / tier 3; `false` for GI-High and below, where reflections
/// populate the top-left quarter of the hit-distance texture).
pub fn set_full_res_reflections(full: bool) {
    FULL_RES_REFL.store(full, Relaxed);
}

/// `LARP_RR_HIT_DISTANCE=0` turns the guide off (on by default while ray reconstruction runs).
pub(crate) fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_RR_HIT_DISTANCE").map_or(true, |v| !matches!(v.trim(), "0" | "off")))
}

/// Reads the `[reflection_width, reflection_height]` little-endian `f32` pair from the resolve
/// pass's reflection-dimensions CBV (`REFL_CBV`) via [`crate::host::read_into`]. Returns `None`
/// when the CBV address is null, smaller than 8 bytes, or unreadable (e.g. crosses a guard page).
/// Computes `base + dwords * 4` and verifies that BOTH the root-table base and the full
/// [`VIEW_DESCRIPTOR_BYTES`] descriptor record (`>= 12` bytes read by `descriptor::view` /
/// `read_record::<3>`) lie within the bound view heap `[heap_start, heap_end)` (P1-RR3).
pub(crate) fn checked_descriptor_handle(
    base: u64,
    dwords: u64,
    heap_start: u64,
    heap_end: u64,
) -> Option<u64> {
    if heap_start == 0 || heap_end <= heap_start {
        return None;
    }
    if base < heap_start || base >= heap_end {
        return None;
    }
    if !(base - heap_start).is_multiple_of(VIEW_DESCRIPTOR_BYTES) {
        return None;
    }
    let offset = dwords.checked_mul(4)?;
    if !offset.is_multiple_of(VIEW_DESCRIPTOR_BYTES) {
        return None;
    }
    let handle = base.checked_add(offset)?;
    let record_end = handle.checked_add(VIEW_DESCRIPTOR_BYTES)?;
    (handle >= heap_start && record_end <= heap_end).then_some(handle)
}

pub(crate) fn read_cbv_refl_size(addr: u64, size: u32) -> Option<[f32; 2]> {
    if addr == 0 || size < 8 {
        return None;
    }
    // Never read title CPU memory inside a GPU-owned (`wcheap` / taken) buffer:
    // the GPU holds the live bytes, and `host::read_into` logs a stale-read error every frame.
    if crate::regions::touches_taken(addr as usize, 8) {
        return None;
    }
    let mut bytes = [0u8; 8];
    if !crate::host::read_into(addr as *const u8, &mut bytes) {
        return None;
    }
    Some([
        f32::from_le_bytes(bytes[0..4].try_into().ok()?),
        f32::from_le_bytes(bytes[4..8].try_into().ok()?),
    ])
}

/// Resolves the active guide dimensions inside `source_size` from the resolve's
/// reflection-size CBV (`cbv_refl_size`). If the CBV is unavailable:
/// - when `source_size` is already unambiguously half-res (or smaller) relative to `render_size`,
///   uses `source_size`;
/// - otherwise suppresses the optional guide (`None`) rather than silently cropping a full-res
///   GI-Ultra guide to its top-left quarter.
pub(crate) fn resolve_active_size(
    source_size: [u32; 2],
    cbv_refl_size: Option<[f32; 2]>,
    render_size: Option<[u32; 2]>,
) -> Option<[u32; 2]> {
    if source_size[0] == 0 || source_size[1] == 0 {
        return None;
    }
    if let Some([rw, rh]) = cbv_refl_size
        && rw.is_finite()
        && rh.is_finite()
        && rw >= 1.0
        && rh >= 1.0
        && rw <= source_size[0] as f32 + 0.5
        && rh <= source_size[1] as f32 + 0.5
    {
        let w = (rw.round() as u32).clamp(1, source_size[0]);
        let h = (rh.round() as u32).clamp(1, source_size[1]);
        return Some([w, h]);
    }
    if let Some([rw, rh]) = render_size
        && rw > 0
        && rh > 0
        && source_size[0] <= rw.div_ceil(2)
        && source_size[1] <= rh.div_ceil(2)
    {
        return Some(source_size);
    }
    None
}

/// Resolves active hit-distance guide dimensions, falling back to the GI tier's
/// reflection resolution (`full_res_refl`) when `cbv_refl_size` is unavailable (`None`)
/// on a full-res source texture (e.g. when `REFL_CBV` resides in a GPU-owned buffer).
/// Invalid/out-of-range CBV values remain suppressed (`None`).
pub(crate) fn resolve_active_size_for_tier(
    source_size: [u32; 2],
    cbv_refl_size: Option<[f32; 2]>,
    render_size: Option<[u32; 2]>,
    full_res_refl: bool,
) -> Option<[u32; 2]> {
    if source_size[0] == 0 || source_size[1] == 0 {
        return None;
    }
    if let Some(active) = resolve_active_size(source_size, cbv_refl_size, render_size) {
        return Some(active);
    }
    if cbv_refl_size.is_none() {
        if full_res_refl {
            Some(source_size)
        } else {
            Some([source_size[0].div_ceil(2), source_size[1].div_ceil(2)])
        }
    } else {
        None
    }
}

/// The D3D12 source copy box covering `[0..active[0], 0..active[1]]`.
pub(crate) fn copy_box(active: [u32; 2]) -> D3D12_BOX {
    D3D12_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: active[0],
        bottom: active[1],
        back: 1,
    }
}

pub(crate) fn invalidate_for_frame(frame: u64) {
    let mut rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
    rings.invalidate_for_frame(frame);
}

#[allow(dead_code)]
pub(crate) fn invalidate() {
    invalidate_for_frame(crate::frame::current());
}

fn snapshot_texture(device: &ID3D12Device, size: [u32; 2]) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our own out value.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, REST, None, &mut made) }.ok()?;
    let made = made?;
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
    Some(made)
}

/// At the resolve's dispatch on `list`: copies the active guide region of its hit-distance
/// texture (`source`, a title texture) into the next ring snapshot.
pub(crate) fn snapshot(list: &HostList, source: usize, cbv_refl_size: Option<[f32; 2]>, frame: u64) {
    if !wanted() || !crate::dlss::rr_active() {
        return;
    }
    if source == 0 {
        invalidate_for_frame(frame);
        return;
    }
    let Some(texture) = crate::resource::host_resource(source as crate::object::This) else {
        invalidate_for_frame(frame);
        return;
    };
    let Some(copy) = crate::resource::host_copy(source as crate::object::This) else {
        invalidate_for_frame(frame);
        return;
    };
    let Some(layout) = list.layout_now(&copy) else {
        invalidate_for_frame(frame);
        return;
    };
    // SAFETY: a live texture's description.
    let desc = unsafe { texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.Width < 1
        || desc.Width > u64::from(u32::MAX)
        || desc.Height < 1
    {
        invalidate_for_frame(frame);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(format = desc.Format.0, width = desc.Width, height = desc.Height,
                "DLSS Ray Reconstruction: the reflections' hit distance is not where it was looked for (no guide)");
        }
        return;
    }
    let source_size = [desc.Width as u32, desc.Height];
    let render_size = crate::dlss::live_sizes().map(|(render, _)| render);
    let Some(active) = resolve_active_size_for_tier(source_size, cbv_refl_size, render_size, FULL_RES_REFL.load(Relaxed)) else {
        invalidate_for_frame(frame);
        static AMBIG: AtomicBool = AtomicBool::new(false);
        if !AMBIG.swap(true, Relaxed) {
            tracing::info!(
                source = format_args!("{}x{}", source_size[0], source_size[1]),
                "DLSS Ray Reconstruction: active reflection guide dimensions unavailable from resolve CBV (suppressing guide)"
            );
        }
        return;
    };
    let Some(host) = crate::host::host() else {
        invalidate_for_frame(frame);
        return;
    };
    let step = {
        let mut rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
        rings.try_acquire_existing(active, frame)
    };
    let (acquired, unused) = match step {
        AcquireStep::Ready(acq) => (Some(acq), Vec::new()),
        AcquireStep::BusyOrStale => (None, Vec::new()),
        AcquireStep::NeedAlloc { generation } => {
            // Allocate candidate ring completely outside `RINGS.lock()` so neither
            // `CreateCommittedResource` nor partial-failure drops run under the mutex (P3-1).
            let Some(candidate): Option<Vec<ID3D12Resource>> =
                (0..RING).map(|_| snapshot_texture(&host.device, active)).collect()
            else {
                return;
            };
            let mut rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
            rings.install_and_acquire(active, frame, generation, candidate)
        }
    };
    drop(unused);
    let Some(Acquired { generation, seq, index: i, texture: snap, lease, retired }) = acquired else {
        return;
    };
    // Retire any replaced ring resources via the command list outside RINGS.lock()
    // so they cannot be released before this flight completes on the GPU (C-10).
    for old in &retired {
        list.keep(old);
    }
    // Hold the per-slot busy lease on this command list so ring wrap never overwrites `snap`
    // while this recording or GPU submission is still active (P1-RR2).
    list.hold(Box::new(lease));
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    let region = copy_box(active);
    // SAFETY: an open list; both textures live (held by the list below); the source goes to copy source and
    // back around the copy, ours from its rest state to copy destination and back.
    unsafe {
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&snap),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.list.ResourceBarrier(&[crate::host::transition(&snap, REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
        // The title's barriers still buffered lead to `layout`: they come first.
        crate::barriers::flush(list);
        crate::barriers::record_textures(&list.list, std::slice::from_ref(&to));
        list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&region));
        crate::barriers::record_textures(&list.list, std::slice::from_ref(&back));
        list.list.ResourceBarrier(&[crate::host::transition(&snap, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
    }
    list.keep(&snap);
    list.hold(Box::new(copy));
    {
        let mut rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
        rings.publish(generation, seq, i, frame);
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            active = format_args!("{}x{}", active[0], active[1]),
            source = format_args!("{}x{}", source_size[0], source_size[1]),
            "DLSS Ray Reconstruction: the reflections' hit distance is taken at their temporal resolve (LARP_RR_HIT_DISTANCE)"
        );
    }
}

/// The newest snapshot paired with its active guide dimensions if captured in the current frame.
pub(crate) fn newest() -> Option<Snapshot> {
    let frame = crate::frame::current();
    let rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
    rings.newest_for_frame(frame).map(|(texture, size, lease)| Snapshot { texture, size, lease })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_size_preserves_half_res_supports_full_res_and_suppresses_ambiguous_missing_cbv() {
        // GI-High / console half-res: full-size source texture with half-res active guide in CBV.
        assert_eq!(
            resolve_active_size([1920, 1080], Some([960.0, 540.0]), Some([1920, 1080])),
            Some([960, 540])
        );
        // GI-Ultra full-res: full-size source texture with full-res active guide in CBV.
        assert_eq!(
            resolve_active_size([1920, 1080], Some([1920.0, 1080.0]), Some([1920, 1080])),
            Some([1920, 1080])
        );
        assert_eq!(
            resolve_active_size([2688, 1560], Some([2688.0, 1560.0]), Some([2688, 1560])),
            Some([2688, 1560])
        );
        assert_eq!(
            resolve_active_size([3840, 2160], Some([3840.0, 2160.0]), Some([3840, 2160])),
            Some([3840, 2160])
        );
        // Unambiguous half-res source texture without CBV still resolves to source_size.
        assert_eq!(
            resolve_active_size([960, 540], None, Some([1920, 1080])),
            Some([960, 540])
        );
        // Ambiguous full-size source with missing/invalid CBV is suppressed (None) rather than
        // silently cropping a full-res GI-Ultra guide to the top-left quarter.
        assert_eq!(resolve_active_size([1920, 1080], None, Some([1920, 1080])), None);
        assert_eq!(resolve_active_size([1920, 1080], Some([f32::NAN, 1080.0]), Some([1920, 1080])), None);
        assert_eq!(resolve_active_size([1920, 1080], Some([4096.0, 2160.0]), Some([1920, 1080])), None);
        assert_eq!(resolve_active_size([0, 1080], Some([960.0, 540.0]), None), None);
        assert_eq!(resolve_active_size([1, 1], Some([1.0, 1.0]), None), Some([1, 1]));
    }

    #[test]
    fn resolve_active_size_for_tier_falls_back_to_half_or_full_when_cbv_missing() {
        // CBV unavailable on full-res source: GI-High (full_res=false) -> top-left quarter.
        assert_eq!(
            resolve_active_size_for_tier([2560, 1440], None, Some([2560, 1440]), false),
            Some([1280, 720])
        );
        assert_eq!(
            resolve_active_size_for_tier([2224, 1248], None, Some([2224, 1248]), false),
            Some([1112, 624])
        );
        // Odd dimensions round up via div_ceil(2).
        assert_eq!(
            resolve_active_size_for_tier([1921, 1081], None, Some([1921, 1081]), false),
            Some([961, 541])
        );
        // CBV unavailable on full-res source: GI-Ultra (full_res=true) -> full source_size.
        assert_eq!(
            resolve_active_size_for_tier([2560, 1440], None, Some([2560, 1440]), true),
            Some([2560, 1440])
        );
        assert_eq!(
            resolve_active_size_for_tier([3840, 2160], None, Some([3840, 2160]), true),
            Some([3840, 2160])
        );
        // Already half-res source texture is never halved twice even when full_res=false.
        assert_eq!(
            resolve_active_size_for_tier([960, 540], None, Some([1920, 1080]), false),
            Some([960, 540])
        );
        // Valid CBV still takes precedence over full_res_refl.
        assert_eq!(
            resolve_active_size_for_tier([1920, 1080], Some([960.0, 540.0]), Some([1920, 1080]), true),
            Some([960, 540])
        );
        // Corrupt / out-of-range CBV stays suppressed (None) instead of guessing.
        assert_eq!(
            resolve_active_size_for_tier([1920, 1080], Some([f32::NAN, 1080.0]), Some([1920, 1080]), false),
            None
        );
        assert_eq!(
            resolve_active_size_for_tier([1920, 1080], Some([4096.0, 2160.0]), Some([1920, 1080]), true),
            None
        );
        assert_eq!(resolve_active_size_for_tier([0, 1080], None, Some([1920, 1080]), false), None);

        // set_full_res_reflections toggles atomic state cleanly and resets to default false.
        set_full_res_reflections(true);
        assert!(FULL_RES_REFL.load(Relaxed));
        set_full_res_reflections(false);
        assert!(!FULL_RES_REFL.load(Relaxed));
    }

    #[test]
    fn copy_box_covers_all_four_quadrants_at_full_res_and_top_left_at_half_res() {
        let half = copy_box([960, 540]);
        assert_eq!((half.left, half.top, half.right, half.bottom, half.front, half.back), (0, 0, 960, 540, 0, 1));
        let full = copy_box([1920, 1080]);
        assert_eq!((full.left, full.top, full.right, full.bottom, full.front, full.back), (0, 0, 1920, 1080, 0, 1));
        for (qx, qy) in [(480u32, 270u32), (1440, 270), (480, 810), (1440, 810)] {
            assert!(qx >= full.left && qx < full.right);
            assert!(qy >= full.top && qy < full.bottom);
        }
        // Compute-queue legal rest state (no PIXEL_SHADER_RESOURCE bit).
        assert_eq!(REST.0 & D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0, 0);
        assert_ne!(REST.0 & D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0, 0);
    }

    #[test]
    fn ring_state_resets_on_transitions_invalidates_on_alloc_fail_and_enforces_frame_and_seq_order() {
        let mut state: RingState<([u32; 2], usize)> = RingState::new();
        let make_ring = |sz: [u32; 2]| Some((0..RING).map(|i| (sz, i)).collect::<Vec<_>>());

        // Frame 10 at half-res (GI-High).
        let a1 = state.acquire([960, 540], 10, make_ring).unwrap();
        assert_eq!(a1.texture, ([960, 540], 0));
        assert!(a1.retired.is_empty());
        assert!(state.newest_for_frame(10).is_none());
        assert!(state.publish(a1.generation, a1.seq, a1.index, 10));
        assert_eq!(state.newest_for_frame(10).map(|(t, sz, _)| (t, sz)), Some((([960, 540], 0), [960, 540])));
        // Frame 11 without resolve must not reuse frame 10's snapshot.
        assert!(state.newest_for_frame(11).is_none());

        // Out-of-order publish within same generation: newer seq wins, older seq is rejected.
        let a1b = state.acquire([960, 540], 11, |_| panic!("must not reallocate")).unwrap();
        let a1c = state.acquire([960, 540], 11, |_| panic!("must not reallocate")).unwrap();
        assert_eq!((a1b.generation, a1c.generation), (a1.generation, a1.generation));
        assert!(a1b.retired.is_empty() && a1c.retired.is_empty());
        assert!(state.publish(a1c.generation, a1c.seq, a1c.index, 11));
        assert!(!state.publish(a1b.generation, a1b.seq, a1b.index, 11), "older acquisition must not overwrite newer snapshot");
        assert_eq!(state.newest_for_frame(11).map(|(t, sz, _)| (t, sz)), Some((([960, 540], 2), [960, 540])));

        // P0-1: Failed allocation on transition to 1920x1080 MUST invalidate the obsolete 960x540 snapshot!
        assert!(state.acquire([1920, 1080], 11, |_| None).is_none());
        assert!(state.newest_for_frame(11).is_none(), "failed resize alloc must not leave obsolete snapshot live");
        assert!(!state.publish(a1.generation, a1c.seq + 1, a1.index, 11), "pre-invalidation generation must be rejected");

        // Subsequent successful transition to full-res GI-Ultra (1920x1080) returns all 4 old slots for retirement.
        let a2 = state.acquire([1920, 1080], 12, make_ring).unwrap();
        assert!(a2.generation > a1.generation);
        assert_eq!(a2.texture, ([1920, 1080], 0));
        assert_eq!(a2.retired, (0..RING).map(|i| ([960, 540], i)).collect::<Vec<_>>());
        assert!(state.publish(a2.generation, a2.seq, a2.index, 12));
        assert_eq!(state.newest_for_frame(12).map(|(t, sz, _)| (t, sz)), Some((([1920, 1080], 0), [1920, 1080])));

        // Dynamic resize to 2688x1560 and back to 960x540.
        let a3 = state.acquire([2688, 1560], 13, make_ring).unwrap();
        assert!(a3.generation > a2.generation);
        assert_eq!(a3.retired, (0..RING).map(|i| ([1920, 1080], i)).collect::<Vec<_>>());
        assert!(state.newest_for_frame(12).is_none());
        assert!(state.publish(a3.generation, a3.seq, a3.index, 13));
        assert_eq!(state.newest_for_frame(13).map(|(t, sz, _)| (t, sz)), Some((([2688, 1560], 0), [2688, 1560])));

        let a4 = state.acquire([960, 540], 14, make_ring).unwrap();
        assert!(a4.generation > a3.generation);
        assert_eq!(a4.retired, (0..RING).map(|i| ([2688, 1560], i)).collect::<Vec<_>>());
        assert!(state.publish(a4.generation, a4.seq, a4.index, 14));
        assert_eq!(state.newest_for_frame(14).map(|(t, sz, _)| (t, sz)), Some((([960, 540], 0), [960, 540])));

        // Older frame (13) arriving after frame 14 cannot acquire, publish, or invalidate frame 14!
        assert!(state.acquire([960, 540], 13, make_ring).is_none());
        assert!(!state.publish(a4.generation, a4.seq + 1, a4.index, 13));
        state.invalidate_for_frame(13);
        assert_eq!(state.newest_for_frame(14).map(|(t, sz, _)| (t, sz)), Some((([960, 540], 0), [960, 540])));
    }

    #[test]
    fn ring_resize_retires_old_textures_for_command_list_hold_and_never_drops_early() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Clone)]
        struct TrackedTex {
            size: [u32; 2],
            slot: usize,
            _guard: Arc<DropGuard>,
        }
        struct DropGuard(Arc<AtomicUsize>);
        impl Drop for DropGuard {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped_960 = Arc::new(AtomicUsize::new(0));
        let dropped_2688 = Arc::new(AtomicUsize::new(0));
        let make = |counter: &Arc<AtomicUsize>| {
            let counter = Arc::clone(counter);
            move |size: [u32; 2]| {
                Some(
                    (0..RING)
                        .map(|slot| TrackedTex {
                            size,
                            slot,
                            _guard: Arc::new(DropGuard(Arc::clone(&counter))),
                        })
                        .collect(),
                )
            }
        };

        let mut state: RingState<TrackedTex> = RingState::new();
        let a0 = state.acquire([960, 540], 1, make(&dropped_960)).unwrap();
        assert!(a0.retired.is_empty());
        assert_eq!(dropped_960.load(Ordering::SeqCst), 0);

        // Same-size acquire and failed resize must NOT drop or retire any 960x540 slot.
        let a1 = state.acquire([960, 540], 2, |_| panic!("unexpected realloc")).unwrap();
        assert!(a1.retired.is_empty());
        drop((a0, a1));
        assert!(state.acquire([2688, 1560], 3, |_| None).is_none());
        assert_eq!(dropped_960.load(Ordering::SeqCst), 0, "failed resize must not drop old ring early");

        // Successful transition 960x540 -> 2688x1560 hands all 4 old textures out in `retired`.
        let a2 = state.acquire([2688, 1560], 4, make(&dropped_2688)).unwrap();
        assert_eq!(a2.retired.len(), RING);
        assert!(a2.retired.iter().enumerate().all(|(i, t)| t.size == [960, 540] && t.slot == i));
        // Simulating `list.keep(old)`: while the command list holds `retired`, zero old textures drop.
        let flight_hold_960 = a2.retired;
        drop(a2.texture);
        assert_eq!(dropped_960.load(Ordering::SeqCst), 0, "old ring must stay alive while flight holds it");

        // Transition 2688x1560 -> 3840x2160 similarly defers 2688x1560 retirement until its flight resets.
        let dropped_3840 = Arc::new(AtomicUsize::new(0));
        let a3 = state.acquire([3840, 2160], 5, make(&dropped_3840)).unwrap();
        assert_eq!(a3.retired.len(), RING);
        let flight_hold_2688 = a3.retired;
        drop(a3.texture);
        assert_eq!(dropped_2688.load(Ordering::SeqCst), 0);

        // Once each flight completes and resets its command list, all 4 retired textures release cleanly.
        drop(flight_hold_960);
        assert_eq!(dropped_960.load(Ordering::SeqCst), RING);
        assert_eq!(dropped_2688.load(Ordering::SeqCst), 0);
        drop(flight_hold_2688);
        assert_eq!(dropped_2688.load(Ordering::SeqCst), RING);
        assert_eq!(dropped_3840.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn checked_descriptor_handle_enforces_bound_heap_and_record_extent() {
        let heap_start = 0x1_0000_0000u64;
        // 256 descriptors * 32 B = 8192 B (covers VIEW +64 B and REFL_CBV +4128 B).
        let heap_end = heap_start + 256 * VIEW_DESCRIPTOR_BYTES;

        // Valid VIEW (+64 B) and REFL_CBV (+4128 B) inside bound heap.
        assert_eq!(checked_descriptor_handle(heap_start, VIEW.1, heap_start, heap_end), Some(heap_start + 64));
        assert_eq!(checked_descriptor_handle(heap_start, REFL_CBV.1, heap_start, heap_end), Some(heap_start + 4128));

        // Exact last descriptor slot (`heap_end - 32`): valid.
        let last_base_view = heap_end - VIEW_DESCRIPTOR_BYTES - VIEW.1 * 4;
        assert_eq!(
            checked_descriptor_handle(last_base_view, VIEW.1, heap_start, heap_end),
            Some(heap_end - VIEW_DESCRIPTOR_BYTES),
        );
        let last_base_cbv = heap_end - VIEW_DESCRIPTOR_BYTES - REFL_CBV.1 * 4;
        assert_eq!(
            checked_descriptor_handle(last_base_cbv, REFL_CBV.1, heap_start, heap_end),
            Some(heap_end - VIEW_DESCRIPTOR_BYTES),
        );

        // Partial record overrun (`record_end > heap_end`) MUST be rejected before read_record::<3>.
        assert_eq!(checked_descriptor_handle(last_base_view + 1, VIEW.1, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(last_base_view + 20, VIEW.1, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(last_base_cbv + 1, REFL_CBV.1, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(heap_end - 32, VIEW.1, heap_start, heap_end), None);

        // Small heap (e.g. 64 descriptors = 2048 B): VIEW (+64) fits, REFL_CBV (+4128) rejected cleanly.
        let small_end = heap_start + 64 * VIEW_DESCRIPTOR_BYTES;
        assert_eq!(checked_descriptor_handle(heap_start, VIEW.1, heap_start, small_end), Some(heap_start + 64));
        assert_eq!(checked_descriptor_handle(heap_start, REFL_CBV.1, heap_start, small_end), None);

        // Out-of-heap bases, null/degenerate heap, and u64 arithmetic overflow all return None.
        assert_eq!(checked_descriptor_handle(heap_start - 32, VIEW.1, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(heap_end, 0, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(heap_start, VIEW.1, 0, heap_end), None);
        assert_eq!(checked_descriptor_handle(heap_start, VIEW.1, heap_start, heap_start), None);
        assert_eq!(checked_descriptor_handle(u64::MAX - 16, VIEW.1, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(heap_start, u64::MAX, heap_start, heap_end), None);
    }

    #[test]
    fn ring_never_overwrites_busy_slots_and_suppresses_guide_when_all_four_in_flight() {
        let mut state: RingState<usize> = RingState::new();
        let make = |_sz: [u32; 2]| Some((0..RING).collect::<Vec<_>>());

        // Hold all 4 producer leases in flight across 4 acquisitions.
        let mut in_flight = Vec::new();
        for f in 1..=RING as u64 {
            let acq = state.acquire([2688, 1560], f, make).expect("free slot");
            assert_eq!(acq.index, (f - 1) as usize);
            assert!(state.publish(acq.generation, acq.seq, acq.index, f));
            in_flight.push(acq);
        }
        // Consumer (`rrdecode`) reads frame 4 during frame 4 and holds slot 3's lease.
        let (_, _, decode_lease_3) = state.newest_for_frame(4).expect("frame 4 published");

        // 5th acquisition while all 4 slots are still held MUST suppress (return None) and invalidate frame 5!
        assert!(state.acquire([2688, 1560], 5, make).is_none());
        assert!(state.newest_for_frame(5).is_none());

        // Releasing producer 3 alone must NOT free slot 3 while `decode_lease_3` is still active!
        let prod_3 = in_flight.remove(3);
        drop(prod_3);
        // Slot 3 is still held by `decode_lease_3`; slots 0..2 still held by producers -> STILL busy!
        assert!(state.acquire([2688, 1560], 5, make).is_none());

        // Once the consumer command list resets (`drop(decode_lease_3)`), slot 3 becomes eligible for reuse!
        drop(decode_lease_3);
        let acq5 = state.acquire([2688, 1560], 5, make).expect("slot 3 now free");
        assert_eq!(acq5.index, 3);
        assert!(state.publish(acq5.generation, acq5.seq, acq5.index, 5));
        assert_eq!(state.newest_for_frame(5).map(|(t, sz, _)| (t, sz)), Some((3, [2688, 1560])));
    }

    #[test]
    fn checked_descriptor_handle_rejects_misaligned_and_reaches_both_overflow_branches() {
        let heap_start = 0x1_0000_0000u64;
        let heap_end = heap_start + 256 * VIEW_DESCRIPTOR_BYTES;

        // Interior / misaligned base (`heap_start + 4`, `+16`, `+28`) MUST be rejected (P1-1).
        for skew in [1u64, 4, 8, 16, 28, 31] {
            assert_eq!(checked_descriptor_handle(heap_start + skew, VIEW.1, heap_start, heap_end), None);
            assert_eq!(checked_descriptor_handle(heap_start + skew, REFL_CBV.1, heap_start, heap_end), None);
        }
        // Misaligned dword offset (not a multiple of 8 dwords = 32 bytes) MUST be rejected.
        assert_eq!(checked_descriptor_handle(heap_start, 1, heap_start, heap_end), None);
        assert_eq!(checked_descriptor_handle(heap_start, 7, heap_start, heap_end), None);

        // Explicitly reach both `checked_add` overflow branches with a valid in-heap aligned base (P3-3).
        let hi_start = u64::MAX - 255; // aligned span: 7 * 32 = 224 bytes fits; base near u64::MAX
        let hi_end = u64::MAX;
        let aligned_near_max = hi_start + 7 * VIEW_DESCRIPTOR_BYTES; // u64::MAX - 31 (in [hi_start, hi_end))
        assert!(aligned_near_max >= hi_start && aligned_near_max < hi_end);
        // 1) `base.checked_add(offset)` overflow (`aligned_near_max + 64` overflows u64).
        assert_eq!(checked_descriptor_handle(aligned_near_max, VIEW.1, hi_start, hi_end), None);
        // 2) `handle.checked_add(VIEW_DESCRIPTOR_BYTES)` overflow (`aligned_near_max + 0 + 32` overflows u64).
        assert_eq!(checked_descriptor_handle(aligned_near_max, 0, hi_start, hi_end), None);
    }

    #[test]
    fn reclaiming_published_slot_clears_newest_and_delayed_resize_cannot_undo_invalidation() {
        let mut state: RingState<usize> = RingState::new();
        let make = |_sz: [u32; 2]| Some((0..RING).collect::<Vec<_>>());

        // Publish slot 0 on frame 10, then drop its producer lease (no decode yet) and hold slots 1..3.
        let a0 = state.acquire([960, 540], 10, make).unwrap();
        assert_eq!(a0.index, 0);
        assert!(state.publish(a0.generation, a0.seq, a0.index, 10));
        assert!(state.newest_for_frame(10).is_some());
        drop(a0); // producer 0 finished/reset, slot 0 is now free while ring.newest still points at 0

        let a1 = state.acquire([960, 540], 10, make).unwrap();
        let a2 = state.acquire([960, 540], 10, make).unwrap();
        let a3 = state.acquire([960, 540], 10, make).unwrap();
        assert_eq!((a1.index, a2.index, a3.index), (1, 2, 3));
        // Still published as slot 0 until slot 0 itself is reclaimed.
        assert_eq!(state.newest_for_frame(10).map(|(t, _, _)| t), Some(0));

        // Same-frame capture reclaims slot 0: MUST clear `ring.newest` immediately under RINGS lock
        // so `rrdecode` cannot lease slot 0 while the new producer overwrites it!
        let a0_reclaimed = state.acquire([960, 540], 10, make).unwrap();
        assert_eq!(a0_reclaimed.index, 0);
        assert!(state.newest_for_frame(10).is_none(), "reclaiming published slot must clear newest");
        // Even after `newest` was cleared on reclaim, a stalled older producer (`a1`? No, `a0`'s seq was
        // already published < `a1.seq`; test a genuinely older stalled producer `a_old` vs newer `a_new`!):
        drop((a1, a2, a3, a0_reclaimed));

        // New P2 regression test: producer `stalled` acquires first (lower seq), producer `newer` acquires
        // second, publishes, and drops; producer `reclaimer` reclaims `newer`'s slot (clearing `newest`);
        // `stalled` MUST still be rejected by `last_published` high-water mark!
        let mut s2: RingState<usize> = RingState::new();
        let stalled = s2.acquire([960, 540], 20, make).unwrap(); // slot 0, seq=1
        let newer = s2.acquire([960, 540], 20, make).unwrap();   // slot 1, seq=2
        let hold2 = s2.acquire([960, 540], 20, make).unwrap();   // slot 2, seq=3
        let hold3 = s2.acquire([960, 540], 20, make).unwrap();   // slot 3, seq=4
        assert!(s2.publish(newer.generation, newer.seq, newer.index, 20));
        drop(newer); // slot 1 is now free while slots 0, 2, 3 remain held
        let reclaimer = s2.acquire([960, 540], 20, make).unwrap();
        assert_eq!(reclaimer.index, 1);
        assert!(s2.newest_for_frame(20).is_none());
        assert!(
            !s2.publish(stalled.generation, stalled.seq, stalled.index, 20),
            "stalled older producer must NOT publish after newer slot was reclaimed"
        );
        assert!(s2.newest_for_frame(20).is_none());
        drop((stalled, hold2, hold3, reclaimer));

        // Delayed out-of-lock resize attempt vs same-frame invalidation (P2-new):
        let AcquireStep::NeedAlloc { generation: gen_a } = state.try_acquire_existing([2688, 1560], 11) else {
            panic!("expected NeedAlloc for resize");
        };
        // Another resolve invalidates frame 11 while thread A is allocating outside the lock.
        state.invalidate_for_frame(11);
        let (acq_a, unused_a) = state.install_and_acquire([2688, 1560], 11, gen_a, vec![10, 11, 12, 13]);
        assert!(acq_a.is_none(), "stale resize attempt must be rejected after same-frame invalidation");
        assert_eq!(unused_a, vec![10, 11, 12, 13], "rejected candidate must be returned to drop outside lock");
        assert!(state.newest_for_frame(11).is_none());
    }

    #[test]
    fn read_cbv_refl_size_skips_gpu_owned_taken_region() {
        let mut buf = [1112.0_f32, 624.0_f32];
        let addr = buf.as_mut_ptr() as usize;
        assert_eq!(read_cbv_refl_size(addr as u64, 8), Some([1112.0, 624.0]));
        assert!(crate::regions::take(addr, 8));
        assert_eq!(read_cbv_refl_size(addr as u64, 8), None);
        assert!(crate::regions::untake(addr));
        assert_eq!(read_cbv_refl_size(addr as u64, 8), Some([1112.0, 624.0]));
    }
}
