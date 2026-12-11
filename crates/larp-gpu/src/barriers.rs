//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Each call goes to the host as one `Barrier` call: its buffer
//! entries as global barriers, one per entry with its four values
//! unchanged (those that order nothing on the host, SyncBefore or
//! SyncAfter NONE, are dropped), and its texture entries as texture
//! barriers on the host textures ([`Read::texture`]). A buffer barrier's
//! resource has no host counterpart: a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. The layer's own waits become global barriers
//! that name what follows them ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy),
//!   with no barrier of the layer's. A list cannot bracket such a read: it
//!   does not know the layout a texture has at its start.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer orders only what it
//! writes itself, the clamp's scratch ([`Wait::ClampAfter`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_GLOBAL, D3D12_BARRIER_TYPE_TEXTURE,
    D3D12_GLOBAL_BARRIER, D3D12_TEXTURE_BARRIER, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

const RT_SYNC: u32 = 0x100 | 0x4000 | 0x80_0000 | 0x100_0000;
const RT_ACCESS: u32 = 0x4000 | 0x8000;

#[inline]
pub(crate) fn stats_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::opts::env_on("LARP_BARRIER_STATS"))
}

#[inline]
pub(crate) fn merge_adjacent_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(larp_core::opts::barrier_merge_adjacent_enabled)
}

#[inline]
pub(crate) fn drop_allbuf_probe_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(larp_core::opts::barrier_drop_allbuf_probe_enabled)
}

#[inline]
pub(crate) fn buffer_tracking_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| stats_enabled() || drop_allbuf_probe_enabled())
}

/// `LARP_BARRIER_SKIP_UNCLAMPED_WIDEN=1` (default OFF): when `W7-INDIRECT-NOSPLIT=1` is active
/// and no indirect clamp dispatch occurred on this command list since the last barrier, skip
/// adding `SYNC_COMPUTE_SHADING` + `ACCESS_SHADER_RESOURCE` to `SYNC_EXECUTE_INDIRECT` barriers.
/// If an indirect clamp/inspect compute dispatch later executes on the list, [`before_indirect_clamp`]
/// emits a just-in-time `ClampBefore` barrier so no hazard can ever occur.
#[inline]
pub(crate) fn skip_unclamped_widen_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_BARRIER_SKIP_UNCLAMPED_WIDEN");
        if on {
            tracing::info!(
                nosplit = larp_core::opts::indirect_nosplit_enabled(),
                "LARP_BARRIER_SKIP_UNCLAMPED_WIDEN: on (active when W7-INDIRECT-NOSPLIT=1 and no clamp ran since last barrier)"
            );
        }
        on
    })
}

/// `LARP_BARRIER_AND_TWIN_STATS=1` (default OFF): release-mode per-frame attribution of
/// `global_barriers`, `global_widened_to_common`, `indirect_widen_skipped`, `texture_barriers`,
/// `depth_twin_copies` (whole / subresource / stencil_buf / plane_passes / MB per frame),
/// and `barrier_only_lists`.
#[inline]
pub(crate) fn barrier_and_twin_stats_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::opts::env_on("LARP_BARRIER_AND_TWIN_STATS");
        if on {
            tracing::info!("LARP_BARRIER_AND_TWIN_STATS: on (periodic 5s + shutdown barrier & depth-twin attribution)");
        }
        on
    })
}

#[inline]
pub(crate) fn track_list_ops() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        barrier_and_twin_stats_enabled()
            || crate::list_coalesce::enabled()
            || crate::list_coalesce::stats_enabled()
            || crate::bubbles::narrow_host_drains()
    })
}

pub(crate) fn consult_toggles() {
    let _ = skip_unclamped_widen_enabled();
    let _ = barrier_and_twin_stats_enabled();
    let _ = track_list_ops();
}

/// Pure helper deciding whether `Read::widen` may be skipped for this barrier call.
#[inline]
pub(crate) fn should_skip_indirect_widen(
    skip_flag: bool,
    nosplit_enabled: bool,
    clamped_since_last_barrier: bool,
) -> bool {
    skip_flag && nosplit_enabled && !clamped_since_last_barrier
}

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
const SYNC_COMPUTE_SHADING: u32 = 0x80;
const SYNC_RAYTRACING: u32 = 0x100;
pub(crate) const SYNC_COPY: u32 = 0x200;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
pub(crate) const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800 | 0x40 | 0x2000 | 0x10000, 0x8, 0x20 | 0x40, 0x1000];
const COMPUTE_LAYOUTS: [u32; 2] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800];

pub(crate) const SYNC_SPLIT: u32 = 0x8000_0000;
const SYNC_COMPUTE_LEGAL: u32 = SYNC_ALL
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_COPY
    | SYNC_EXECUTE_INDIRECT
    | SYNC_ALL_SHADING
    | 0x2000 // NON_PIXEL_SHADING
    | 0x4000
    | 0x8000
    | 0x80_0000
    | 0x100_0000;
const SYNC_GRAPHICS_STAGES: u32 = 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x400;
const ACCESS_COMPUTE_LEGAL: u32 =
    0x2 | ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE | 0x4000 | 0x8000;
const GRAPHICS_ONLY_LEGACY_STATES: u32 =
    0x2 // INDEX_BUFFER
    | 0x4 // RENDER_TARGET
    | 0x10 // DEPTH_WRITE
    | 0x20 // DEPTH_READ
    | 0x80 // PIXEL_SHADER_RESOURCE
    | 0x100 // STREAM_OUT
    | 0x1000 // RESOLVE_DEST
    | 0x2000 // RESOLVE_SOURCE
    | 0x1_0000 // VIDEO_DECODE_READ
    | 0x2_0000 // VIDEO_DECODE_WRITE
    | 0x4_0000 // VIDEO_PROCESS_READ
    | 0x8_0000 // VIDEO_PROCESS_WRITE
    | 0x20_0000 // VIDEO_ENCODE_READ
    | 0x80_0000 // VIDEO_ENCODE_WRITE
    | 0x100_0000; // SHADING_RATE_SOURCE

/// Whether a title texture barrier layout is NOT compute-legal and must run on `DIRECT`.
/// Uses a strict allow-list of D3D12 compute-compatible layouts so `RENDER_TARGET`,
/// `DEPTH_STENCIL_*`, `RESOLVE_*`, `SHADING_RATE_SOURCE`, `VIDEO_*`, `DIRECT_QUEUE_*`,
/// `DISPLAYED` (mapped to `COMMON` by `side()` before this check), and any unknown future layouts fail safe to `DIRECT`.
pub(crate) fn has_graphics_only_layout(layout: u32) -> bool {
    !matches!(
        layout,
        LAYOUT_UNDEFINED
            | LAYOUT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_UNORDERED_ACCESS
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_COPY_SOURCE
            | LAYOUT_COPY_DEST
            | 24..=29 // D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_*
    )
}

/// Whether copying to/from `copy` requires a `DIRECT` command list (depth-stencil,
/// MSAA, or any subresource currently in a graphics-only layout).
pub(crate) fn copy_texture_needs_direct(copy: &crate::resource::HostTexture) -> bool {
    const DEPTH_STENCIL: u32 = 0x2;
    // SAFETY: live D3D12 resource.
    copy.flags() & DEPTH_STENCIL != 0
        || unsafe { copy.texture.GetDesc() }.SampleDesc.Count > 1
        || copy.layouts().into_iter().any(|(_, layout)| has_graphics_only_layout(layout))
}

/// Sanitizes `sync` to be legal on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` list.
/// Per D3D12 Enhanced Barriers, `SYNC_SPLIT` must be the sole bit when set.
pub(crate) fn sanitize_compute_sync(sync: u32) -> u32 {
    if sync == SYNC_NONE {
        return SYNC_NONE;
    }
    if sync & SYNC_SPLIT != 0 {
        return SYNC_SPLIT;
    }
    if sync & SYNC_ALL != 0 {
        return SYNC_ALL;
    }
    let mut out = sync & SYNC_COMPUTE_LEGAL;
    if sync & SYNC_GRAPHICS_STAGES != 0 {
        out |= SYNC_COMPUTE_SHADING;
    }
    if out == 0 {
        out = SYNC_COMPUTE_SHADING;
    }
    out
}

/// Sanitizes `access` to be legal on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` list.
pub(crate) fn sanitize_compute_access(access: u32) -> u32 {
    if access == ACCESS_COMMON || access == ACCESS_NO_ACCESS {
        return access;
    }
    access & ACCESS_COMPUTE_LEGAL
}

/// Identity hook kept for call-site symmetry; graphics-only layouts (including
/// `DIRECT_QUEUE_*` 18..=23 and `LAYOUT_DISPLAYED`) promote the list via
/// [`has_graphics_only_layout`] rather than rewriting `LayoutBefore`/`LayoutAfter`.
pub(crate) fn sanitize_compute_layout(layout: u32) -> u32 {
    let _ = LAYOUT_DIRECT_GENERIC_READ;
    layout
}

/// Sanitizes one `(layout, access, sync)` barrier side for `D3D12_COMMAND_LIST_TYPE_COMPUTE`:
/// sanitizes sync first, forcing `ACCESS_NO_ACCESS` only when sanitized sync is `SYNC_NONE`,
/// otherwise clamping access to the target layout while preserving non-NONE `SyncBefore`.
fn sanitize_compute_side(side: (u32, u32, u32)) -> (u32, u32, u32) {
    let layout = sanitize_compute_layout(side.0);
    let sync = sanitize_compute_sync(side.2);
    let access = if sync == SYNC_NONE {
        ACCESS_NO_ACCESS
    } else {
        clamp_texture_access_to_layout(layout, sanitize_compute_access(side.1))
    };
    (layout, access, sync)
}

fn clamp_texture_access_to_layout(layout: u32, access: u32) -> u32 {
    if layout == LAYOUT_UNDEFINED || (access & ACCESS_NO_ACCESS) != 0 {
        return ACCESS_NO_ACCESS;
    }
    let is_common = matches!(layout, LAYOUT_COMMON | 24);
    let allowed = match layout {
        LAYOUT_COMMON | 24 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE | ACCESS_UNORDERED_ACCESS,
        LAYOUT_GENERIC_READ | 25 => ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS | 26 => ACCESS_UNORDERED_ACCESS,
        LAYOUT_SHADER_RESOURCE | 27 => ACCESS_SHADER_RESOURCE,
        LAYOUT_COPY_SOURCE | 28 => ACCESS_COPY_SOURCE,
        LAYOUT_COPY_DEST | 29 => ACCESS_COPY_DEST,
        _ => ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE | ACCESS_UNORDERED_ACCESS,
    };
    // Per D3D12 Enhanced Barriers, ACCESS_COMMON (0) is ONLY valid with COMMON layouts.
    // On non-COMMON compute layouts (GENERIC_READ, SHADER_RESOURCE, UNORDERED_ACCESS, COPY_*),
    // either an incoming ACCESS_COMMON or stripping graphics-only bits down to 0 must map to
    // the layout's legal compute access mask rather than emitting illegal ACCESS_COMMON.
    if access == ACCESS_COMMON {
        return if is_common { ACCESS_COMMON } else { allowed };
    }
    let clamped = access & allowed;
    if clamped == 0 {
        if is_common { ACCESS_COMMON } else { allowed }
    } else {
        clamped
    }
}

/// Whether a legacy `D3D12_RESOURCE_STATES` mask contains graphics-only states
/// illegal on a `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list.
pub(crate) fn has_graphics_only_legacy_state(state: u32) -> bool {
    state & GRAPHICS_ONLY_LEGACY_STATES != 0
}

/// Strips graphics-only legacy states (`PIXEL_SHADER_RESOURCE`, `RENDER_TARGET`,
/// `DEPTH_*`, `INDEX_BUFFER`, `STREAM_OUT`, `RESOLVE_*`, `SHADING_RATE_SOURCE`)
/// so a `ResourceBarrier` transition is valid on a `COMPUTE` command list.
pub(crate) fn sanitize_compute_legacy_state(state: u32) -> u32 {
    state & !GRAPHICS_ONLY_LEGACY_STATES
}

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    pub(crate) resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    pub(crate) flags: u32,
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23)
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)` (the module's notes say why
/// each). `depth_unordered`: the texture is a depth texture the title also
/// asks unordered access for.
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
            if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    }
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23),
        _ => false,
    }
}

/// Whether `D3D12_BARRIER_SUBRESOURCE_RANGE` `sub` covers flattened
/// `subresource` on a texture of `shape = [mips, slices, planes]`.
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let mip = subresource % mips;
    let slice = (subresource / mips) % slices;
    let plane = subresource / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

/// Resolves the current host layout of flattened `subresource` starting from
/// `initial` and applying barrier `(sub, layout)` entries in recording order.
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
        }
    }
    Some(layout)
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    bracket_for(texture, access, false)
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`] or [`ACCESS_SHADER_RESOURCE`]) and back.
pub(crate) fn around_for(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32, compute: bool) -> [Texture; 2] {
    let [mut to, mut from] = around(texture, sub, layout, access);
    if compute {
        for b in [&mut to, &mut from] {
            b.sync = b.sync.map(sanitize_compute_sync);
            b.access = b.access.map(sanitize_compute_access);
            b.layout = b.layout.map(sanitize_compute_layout);
            for i in 0..2 {
                b.access[i] = if b.sync[i] == SYNC_NONE {
                    ACCESS_NO_ACCESS
                } else {
                    clamp_texture_access_to_layout(b.layout[i], b.access[i])
                };
            }
        }
    }
    [to, from]
}

pub(crate) fn bracket_for(texture: &crate::resource::HostTexture, access: u32, compute: bool) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around_for(&texture.texture, sub, layout, access, compute);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    use windows::core::Interface;
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    let resource = texture.as_raw();
    // (UNDEFINED holds no access, and is left and entered with no sync.)
    let (sync, held) = if layout == LAYOUT_UNDEFINED { (SYNC_NONE, ACCESS_NO_ACCESS) } else { (SYNC_ALL, ACCESS_COMMON) };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// Diagnostics (the pass recorder's and the capture's copies inside a
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

pub(crate) fn record_host_textures(list: &HostList, barriers: &[Texture]) {
    if !barriers.is_empty() {
        record(&list.list7, &[], barriers);
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

impl Global {
    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes_for(&self, compute: bool) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_COMMON || after == ACCESS_COMMON {
            return after == ACCESS_COMMON && before != ACCESS_NO_ACCESS;
        }
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        let layouts: &[u32] = if compute { &COMPUTE_LAYOUTS } else { &LAYOUTS };
        let textures = (before | after) & layouts.iter().fold(0, |all, l| all | l);
        layouts.iter().any(|layout| textures & !layout == 0)
    }

    pub(crate) fn sanitize_for_compute(mut self) -> Self {
        self.sync = self.sync.map(sanitize_compute_sync);
        self.access = self.access.map(sanitize_compute_access);
        self
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::widen`]).
    widened: u32,
    /// Kept entries given any access ([`Read::host_access`]).
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in.
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// `true` while every group/entry in the title call is a pure buffer
    /// barrier with known backing and no global/texture/indirect/RT/unknown
    /// fallback.
    all_buf_only: bool,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
fn read(count: u32, groups: *const u8, read: &mut Read, compute: bool) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.refused = 0;
    read.all_buf_only = true;
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        read.all_buf_only = false;
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        let check_allbuf = buffer_tracking_enabled();
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                read.all_buf_only = false;
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        let before_kept = read.kept.len();
                        read.take(g);
                        if check_allbuf && read.all_buf_only && read.kept.len() > before_kept {
                            let is_indirect_or_rt = g.orders_indirect()
                                || (r.sync[0] | r.sync[1]) & (SYNC_EXECUTE_INDIRECT | RT_SYNC) != 0
                                || (r.access[0] | r.access[1]) & (ACCESS_INDIRECT_ARGUMENT | RT_ACCESS) != 0;
                            if !g.known()
                                || is_indirect_or_rt
                                || !crate::shadow::has_known_buffer_backing(r.resource, r.offset, r.size)
                            {
                                read.all_buf_only = false;
                            }
                        }
                    }
                }
                GROUP_TEXTURE => {
                    read.all_buf_only = false;
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r, compute);
                    }
                }
                _ => {
                    read.all_buf_only = false;
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            self.widened += u32::from(*g != before);
        }
    }

    /// Counts how many kept global barriers *would* be widened for an indirect clamp read,
    /// without mutating them (used when `LARP_BARRIER_SKIP_UNCLAMPED_WIDEN=1` skips widening).
    fn dedup_globals(&mut self) {
        static DEDUP: larp_core::opts::Toggle = larp_core::opts::Toggle::new("W10C-BARRIER-DEDUP", false);
        if self.kept.len() > 1 && DEDUP.get() {
            drop_subsumed(&mut self.kept);
        }
    }

    fn count_widenable(&self) -> u32 {
        let mut n = 0u32;
        for g in &self.kept {
            let mut copy = *g;
            if copy.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                copy.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if copy.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                copy.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            n += u32::from(copy != *g);
        }
        n
    }

    /// The kept entries whose access pair D3D12 refuses in a global barrier
    /// ([`Global::global_takes`]: the title states them of one buffer)
    /// keep their syncs, which order, and name any access before and
    /// after.
    fn host_access(&mut self, compute: bool) {
        for g in &mut self.kept {
            if compute {
                *g = g.sanitize_for_compute();
            }
            if !g.global_takes_for(compute) {
                g.access = [ACCESS_COMMON, ACCESS_COMMON];
                self.any_access += 1;
            }
        }
        if self.any_access > 0 && barrier_and_twin_stats_enabled() {
            BT_STATS[BT_GLOBAL_WIDENED_COMMON].fetch_add(u64::from(self.any_access), Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord, compute: bool) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let [mut before, mut after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], depth_unordered));
        if compute {
            before = sanitize_compute_side(before);
            after = sanitize_compute_side(after);
        }
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        if let Some(twin) = twin {
            // The shaders' unordered access is the twin's, a texture the
            // entry does not name: its sync and access also as a global
            // barrier, which orders the twin's writes and reads as the
            // entry orders the depth texture's.
            self.take(Global { sync: r.sync, access: r.access });
            let [from, to] = r.layout;
            if to == LAYOUT_UNORDERED_ACCESS && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((true, at, twin, r.sub));
            } else if from == LAYOUT_UNORDERED_ACCESS && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((false, at, twin, r.sub));
            }
        }
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        #[cfg(feature = "diagnostics")]
        if compute && r.sub[1] == 0 && r.sub[0] == ALL_SUBRESOURCES {
            if let Some(t) = self.told.iter_mut().rfind(|t| t.0 == r.resource) {
                t.1 = after.0;
            }
        }
        self.says.push((at, written_layout(r.layout[1])));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else {
            self.keep(g);
        }
    }
}

fn drop_subsumed(kept: &mut Vec<Global>) {
    let mut held = 0;
    for at in 0..kept.len() {
        let g = kept[at];
        if kept[..held].iter().any(|&k| crate::list_coalesce::global_subsumes(k, g)) {
            continue;
        }
        let mut still = 0;
        for k in 0..held {
            let earlier = kept[k];
            if !crate::list_coalesce::global_subsumes(g, earlier) {
                kept[still] = earlier;
                still += 1;
            }
        }
        kept[still] = g;
        held = still + 1;
    }
    kept.truncate(held);
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// Just-in-time barrier before an indirect clamp/inspect compute dispatch when
    /// `LARP_BARRIER_SKIP_UNCLAMPED_WIDEN=1` skipped widening an earlier `EXECUTE_INDIRECT` barrier.
    ClampBefore,
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    CopyBetween,
    /// After a copy on the card.
    CopyAfter,
    /// Before the byte dump's copies (`LARP_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::ClampBefore => Global {
                sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            },
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampBefore => "before a clamp (JIT unwidened indirect)",
            Wait::ClampAfter => "after a clamp",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampBefore => stats::SITE_CLAMP_AFTER,
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    let g = wait.global();
    let g = if list.is_compute() { g.sanitize_for_compute() } else { g };
    submit_enhanced(list, &[g], &[], BarrierSite::Host, false);
}

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures` (not both empty), a group of each kind there is.
fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    let mut groups = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout
    // and `Texture` `D3D12_TEXTURE_BARRIER`'s, the barriers outlive the
    // call, and the textures they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::widen`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
/// Pre-scans `groups` without mutating texture or list state to determine
/// whether any buffer/texture barrier requires a `DIRECT` command list
/// (`SYNC_SPLIT`, graphics-only layouts, or depth-unordered twins).
pub(crate) fn title_groups_need_direct(count: u32, groups: *const u8) -> bool {
    if groups.is_null() || count > MOST_GROUPS {
        return false;
    }
    // SAFETY: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    for group in groups {
        if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
            continue;
        }
        if group.kind == GROUP_BUFFER {
            // SAFETY: the group holds `count` buffer barriers.
            let records = unsafe { std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize) };
            if records.iter().any(|r| (r.sync[0] | r.sync[1]) & SYNC_SPLIT != 0) {
                return true;
            }
            continue;
        }
        if group.kind != GROUP_TEXTURE {
            continue;
        }
        // SAFETY: the group holds `count` texture barriers.
        let records = unsafe { std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize) };
        for r in records {
            if (r.sync[0] | r.sync[1]) & SYNC_SPLIT != 0 {
                return true;
            }
            let resource = r.resource as crate::object::This;
            if resource.is_null() {
                continue;
            }
            let Some((copy, twin)) = crate::resource::host_side(resource) else {
                continue;
            };
            if copy.rest().is_some() {
                continue;
            }
            let depth_unordered = crate::resource::depth_and_unordered(resource);
            let b_layout = side(r.layout[0], r.access[0], r.sync[0], depth_unordered).0;
            let a_layout = side(r.layout[1], r.access[1], r.sync[1], depth_unordered).0;
            if has_graphics_only_layout(b_layout)
                || has_graphics_only_layout(a_layout)
                || twin.is_some()
                || depth_unordered
            {
                return true;
            }
        }
    }
    false
}

/// Whether a legacy texture transition needs a `DIRECT` command list.
pub(crate) fn title_transition_needs_direct(resource: crate::object::This, before: u32, after: u32) -> bool {
    if resource.is_null() {
        return false;
    }
    let Some((copy, twin)) = crate::resource::host_side(resource) else {
        return false;
    };
    if copy.rest().is_some() {
        return false;
    }
    let depth_unordered = crate::resource::depth_and_unordered(resource);
    let b_layout = side(state_layout(before), ACCESS_COMMON, SYNC_ALL, depth_unordered).0;
    let a_layout = side(state_layout(after), ACCESS_COMMON, SYNC_ALL, depth_unordered).0;
    has_graphics_only_layout(b_layout)
        || has_graphics_only_layout(a_layout)
        || twin.is_some()
        || depth_unordered
}

pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    READ.with_borrow_mut(|read| {
        let compute = list.is_compute();
        self::read(count, groups, read, compute);
        let skip_widen = should_skip_indirect_widen(
            skip_unclamped_widen_enabled(),
            larp_core::opts::indirect_nosplit_enabled(),
            list.clamped_indirect_since_barrier.swap(false, Relaxed),
        );
        if skip_widen {
            let skipped = read.count_widenable();
            if skipped > 0 {
                list.unwidened_indirect_barrier.store(true, Relaxed);
                if barrier_and_twin_stats_enabled() {
                    BT_STATS[BT_INDIRECT_WIDEN_SKIPPED].fetch_add(u64::from(skipped), Relaxed);
                }
            }
        } else {
            read.widen();
            if read.widened > 0 && barrier_and_twin_stats_enabled() {
                BT_STATS[BT_INDIRECT_WIDEN_APPLIED].fetch_add(u64::from(read.widened), Relaxed);
            }
        }
        read.host_access(compute);
        read.dedup_globals();
        if crate::list_coalesce::dedup_barrier_call_enabled() {
            crate::list_coalesce::dedup_globals_in_place(&mut read.kept, compute);
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        for (texture, &(at, says)) in read.textures.iter().zip(&read.says) {
            list.stated(&read.copies[at], texture.sub, texture.layout[1], says);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
            list.twin_out(&read.copies[*at], twin, *sub);
        }
        filter_post_stated_title_barriers(
            &mut read.kept,
            &mut read.textures,
            read.orders_indirect,
            crate::bubbles::barrier_skip_reads(),
            crate::list_coalesce::dedup_barrier_call_enabled(),
        );
        let non_empty = !(read.kept.is_empty() && read.textures.is_empty());
        if non_empty {
            let is_all_buffer_only = buffer_tracking_enabled()
                && read.all_buf_only
                && !read.kept.is_empty()
                && read.textures.is_empty()
                && read.twins.is_empty()
                && !read.orders_indirect;
            if is_all_buffer_only {
                if stats_enabled() {
                    BARRIER_STATS[B_ALLBUF].fetch_add(1, Relaxed);
                }
                if drop_allbuf_probe_enabled() {
                    if stats_enabled() {
                        BARRIER_STATS[B_DROPPED_ALLBUF].fetch_add(1, Relaxed);
                    }
                    read.textures.clear();
                    read.copies.clear();
                    read.twins.clear();
                    return read.orders_indirect;
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            submit_enhanced(list, &read.kept, &read.textures, BarrierSite::Title, is_all_buffer_only);
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        // (The list holds the textures from here: `HostList::stated`.)
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        if read.orders_indirect
            && read.kept.iter().any(|g| {
                g.orders_indirect()
                    && (g.access[0] == ACCESS_COMMON
                        || g.access[0] & (ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST) != 0
                        || g.sync[0] & (SYNC_ALL | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | SYNC_COPY) != 0)
            })
        {
            list.note_uav_indirect_barrier();
        }
        read.orders_indirect
    })
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
#[inline]
fn filter_post_stated_title_barriers(
    kept: &mut Vec<Global>,
    textures: &mut Vec<Texture>,
    orders_indirect: bool,
    skip_reads: bool,
    dedup_call: bool,
) {
    if skip_reads && !orders_indirect {
        kept.retain(|g| !crate::bubbles::reads_only(g.sync, g.access));
        textures.retain(|t| !crate::bubbles::texture_reads_only(t.sync, t.access, t.layout, t.flags));
    }
    if dedup_call && !textures.is_empty() {
        textures.retain(|t| !crate::list_coalesce::is_noop_texture_barrier(t));
    }
}

pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    let record = TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: [ACCESS_COMMON, ACCESS_COMMON],
        layout: [state_layout(before), state_layout(after)],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let group = Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&record).cast() };
    title_groups(list, 1, std::ptr::from_ref(&group).cast());
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    if lead_sync_deferrable(list) {
        list.lead_sync.store(true, Relaxed);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    submit_enhanced(list, &[FULL], &[], BarrierSite::Host, false);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

fn lead_sync_deferrable(list: &HostList) -> bool {
    crate::bubbles::narrow_host_drains()
        && !crate::list_coalesce::enabled()
        && !list.has_non_barrier_work.load(Relaxed)
        && !list.has_barrier.load(Relaxed)
        && list.untouched()
}

pub(crate) fn lead_sync_left_empty(list: &HostList) -> bool {
    !list.has_non_barrier_work.load(Relaxed)
        && !list.has_barrier.load(Relaxed)
        && !list.has_profiling_stamps()
        && list.untouched()
}

const B_TOTAL: usize = 0;
const B_TITLE: usize = 1;
const B_HOST: usize = 2;
const B_ADJACENT: usize = 3;
const B_ALLBUF: usize = 4;
const B_SAVED: usize = 5;
const B_DROPPED_ALLBUF: usize = 6;
pub(crate) const BARRIER_STAT_COUNT: usize = 7;

pub(crate) type BarrierStatsSnapshot = [u64; BARRIER_STAT_COUNT];

static BARRIER_STATS: [AtomicU64; BARRIER_STAT_COUNT] =
    [const { AtomicU64::new(0) }; BARRIER_STAT_COUNT];

const PHASE_SLOTS: usize = 256;
const PHASE_UNSCOPED_SLOT: usize = PHASE_SLOTS;
const PHASE_BUCKETS: usize = PHASE_SLOTS + 1;

static PHASE_BARRIER_STATS: [[AtomicU64; 5]; PHASE_BUCKETS] =
    [const { [const { AtomicU64::new(0) }; 5] }; PHASE_BUCKETS];
static PHASE_BARRIER_OVERFLOW: std::sync::Mutex<std::collections::BTreeMap<u32, [u64; 5]>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[inline]
fn has_uav_barrier(globals: &[Global], textures: &[Texture]) -> bool {
    globals
        .iter()
        .any(|g| (g.access[0] | g.access[1]) & ACCESS_UNORDERED_ACCESS != 0)
        || textures.iter().any(|t| {
            (t.access[0] | t.access[1]) & ACCESS_UNORDERED_ACCESS != 0
                || t.layout[0] == LAYOUT_UNORDERED_ACCESS
                || t.layout[1] == LAYOUT_UNORDERED_ACCESS
        })
}

fn record_phase_barrier(
    phase_id: Option<u32>,
    globals: &[Global],
    textures: &[Texture],
    is_allbuf: bool,
) {
    let uav = u64::from(has_uav_barrier(globals, textures));
    let buf = u64::from(!globals.is_empty());
    let tex = u64::from(!textures.is_empty());
    let allbuf = u64::from(is_allbuf);
    let slot = match phase_id {
        Some(id) if (id as usize) < PHASE_SLOTS => Some(id as usize),
        None => Some(PHASE_UNSCOPED_SLOT),
        Some(id) => {
            let mut guard = PHASE_BARRIER_OVERFLOW
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(id).or_insert([0; 5]);
            entry[0] += 1;
            entry[1] += uav;
            entry[2] += buf;
            entry[3] += tex;
            entry[4] += allbuf;
            None
        }
    };
    if let Some(idx) = slot {
        let bucket = &PHASE_BARRIER_STATS[idx];
        bucket[0].fetch_add(1, Relaxed);
        if uav != 0 {
            bucket[1].fetch_add(uav, Relaxed);
        }
        if buf != 0 {
            bucket[2].fetch_add(buf, Relaxed);
        }
        if tex != 0 {
            bucket[3].fetch_add(tex, Relaxed);
        }
        if allbuf != 0 {
            bucket[4].fetch_add(allbuf, Relaxed);
        }
    }
}

fn collect_top_phase_barriers(limit: usize) -> Vec<(String, [u64; 5])> {
    let mut rows: Vec<(String, [u64; 5])> = Vec::new();
    for (idx, bucket) in PHASE_BARRIER_STATS.iter().enumerate() {
        let total = bucket[0].load(Relaxed);
        if total == 0 {
            continue;
        }
        let counts = [
            total,
            bucket[1].load(Relaxed),
            bucket[2].load(Relaxed),
            bucket[3].load(Relaxed),
            bucket[4].load(Relaxed),
        ];
        let label = if idx == PHASE_UNSCOPED_SLOT {
            "unscoped".to_owned()
        } else {
            idx.to_string()
        };
        rows.push((label, counts));
    }
    {
        let guard = PHASE_BARRIER_OVERFLOW
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (&id, &counts) in guard.iter() {
            if counts[0] > 0 {
                rows.push((id.to_string(), counts));
            }
        }
    }
    rows.sort_unstable_by(|a, b| b.1[0].cmp(&a.1[0]).then_with(|| a.0.cmp(&b.0)));
    rows.truncate(limit);
    rows
}

pub(crate) fn stats_snapshot() -> BarrierStatsSnapshot {
    if !stats_enabled() {
        return [0; BARRIER_STAT_COUNT];
    }
    BARRIER_STATS.each_ref().map(|c| c.load(Relaxed))
}

pub(crate) fn write_stats_json(
    out: &mut String,
    start: BarrierStatsSnapshot,
    end: BarrierStatsSnapshot,
    frames: u64,
) {
    let counts: BarrierStatsSnapshot =
        std::array::from_fn(|i| end[i].saturating_sub(start[i]));
    let frames_f = frames.max(1) as f64;
    let _ = write!(
        out,
        ",\"barrier_stats\":{{\"total_enhanced_calls\":{},\"title_barrier_calls\":{},\"host_barrier_calls\":{},\"adjacent_mergeable_calls\":{},\"all_buffer_only_calls\":{},\"merged_saved_calls\":{},\"dropped_allbuf_calls\":{},\"per_frame\":{{\"total_enhanced_calls\":{:.3},\"title_barrier_calls\":{:.3},\"host_barrier_calls\":{:.3},\"adjacent_mergeable_calls\":{:.3},\"all_buffer_only_calls\":{:.3},\"merged_saved_calls\":{:.3},\"dropped_allbuf_calls\":{:.3}}}}}",
        counts[B_TOTAL],
        counts[B_TITLE],
        counts[B_HOST],
        counts[B_ADJACENT],
        counts[B_ALLBUF],
        counts[B_SAVED],
        counts[B_DROPPED_ALLBUF],
        counts[B_TOTAL] as f64 / frames_f,
        counts[B_TITLE] as f64 / frames_f,
        counts[B_HOST] as f64 / frames_f,
        counts[B_ADJACENT] as f64 / frames_f,
        counts[B_ALLBUF] as f64 / frames_f,
        counts[B_SAVED] as f64 / frames_f,
        counts[B_DROPPED_ALLBUF] as f64 / frames_f,
    );
}

const BT_GLOBAL_BARRIERS: usize = 0;
const BT_GLOBAL_WIDENED_COMMON: usize = 1;
const BT_INDIRECT_WIDEN_SKIPPED: usize = 2;
const BT_INDIRECT_WIDEN_APPLIED: usize = 3;
const BT_CLAMP_BEFORE_JIT: usize = 4;
const BT_TEXTURE_BARRIERS: usize = 5;
const BT_TWIN_WHOLE: usize = 6;
const BT_TWIN_SUBRESOURCE: usize = 7;
const BT_TWIN_STENCIL_BUF: usize = 8;
const BT_TWIN_PLANE_PASSES: usize = 9;
const BT_TWIN_BYTES: usize = 10;
const BT_BARRIER_ONLY_LISTS: usize = 11;
const BT_TOTAL_CLOSED_LISTS: usize = 12;
const BT_COUNT: usize = 13;

static BT_STATS: [std::sync::atomic::AtomicU64; BT_COUNT] =
    [const { std::sync::atomic::AtomicU64::new(0) }; BT_COUNT];
static BT_LAST_SNAP: std::sync::Mutex<([u64; BT_COUNT], u64)> =
    std::sync::Mutex::new(([0; BT_COUNT], 0));
static BT_PERIODIC_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TwinCopyKind {
    Whole,
    Subresource,
    StencilBuf,
}

#[inline]
pub(crate) fn note_twin_copy(kind: TwinCopyKind, bytes: u64) {
    if !barrier_and_twin_stats_enabled() {
        return;
    }
    let slot = match kind {
        TwinCopyKind::Whole => BT_TWIN_WHOLE,
        TwinCopyKind::Subresource => BT_TWIN_SUBRESOURCE,
        TwinCopyKind::StencilBuf => BT_TWIN_STENCIL_BUF,
    };
    BT_STATS[slot].fetch_add(1, Relaxed);
    if bytes > 0 {
        BT_STATS[BT_TWIN_BYTES].fetch_add(bytes, Relaxed);
    }
}

#[inline]
pub(crate) fn note_twin_plane_pass() {
    if barrier_and_twin_stats_enabled() {
        BT_STATS[BT_TWIN_PLANE_PASSES].fetch_add(1, Relaxed);
    }
}

/// Called right before any indirect clamp/inspect compute dispatch executes on `list`.
/// Marks that a clamp ran since the last barrier and emits a just-in-time `ClampBefore`
/// barrier if `LARP_BARRIER_SKIP_UNCLAMPED_WIDEN=1` skipped widening an earlier
/// `SYNC_EXECUTE_INDIRECT` barrier on this list.
#[inline]
pub(crate) fn before_indirect_clamp(list: &HostList) {
    if skip_unclamped_widen_enabled() {
        list.clamped_indirect_since_barrier.store(true, Relaxed);
        if list.unwidened_indirect_barrier.swap(false, Relaxed) {
            if barrier_and_twin_stats_enabled() {
                BT_STATS[BT_CLAMP_BEFORE_JIT].fetch_add(1, Relaxed);
            }
            wait(list, Wait::ClampBefore);
        }
    }
}

/// Called before recording a legacy `ResourceBarrier` (flushes pending enhanced barriers
/// and marks `has_barrier` without falsely counting a barrier as non-barrier GPU work).
#[inline]
pub(crate) fn on_legacy_barrier(list: &HostList) {
    if crate::list_coalesce::defer_barriers_enabled() {
        crate::list_coalesce::flush_deferred_to_list(list);
    }
    if crate::list_coalesce::coalesce_barriers_enabled() {
        list.has_opaque_legacy_barrier.store(true, Relaxed);
    }
    if track_list_ops() {
        list.has_barrier.store(true, Relaxed);
    }
    if stats_enabled() {
        list.barrier_since_work.store(false, Relaxed);
    }
    if merge_adjacent_enabled() {
        flush_pending_barriers(list);
    }
}

/// Called before recording a legacy `pResource == NULL` UAV barrier in `CoalesceMode::Fast`:
/// keeps the list eligible as `BarrierOnly` (does NOT mark `has_opaque_legacy_barrier`).
#[inline]
pub(crate) fn on_null_uav_legacy_barrier(list: &HostList) {
    if track_list_ops() {
        list.has_barrier.store(true, Relaxed);
    }
    if stats_enabled() {
        list.barrier_since_work.store(false, Relaxed);
    }
    if merge_adjacent_enabled() {
        flush_pending_barriers(list);
    }
}

#[inline]
pub(crate) fn on_list_closed(list: &HostList) {
    if !barrier_and_twin_stats_enabled() {
        return;
    }
    BT_STATS[BT_TOTAL_CLOSED_LISTS].fetch_add(1, Relaxed);
    if list.has_barrier.load(Relaxed) && !list.has_non_barrier_work.load(Relaxed) {
        BT_STATS[BT_BARRIER_ONLY_LISTS].fetch_add(1, Relaxed);
    }
}

fn log_barrier_and_twin_stats(tag: &str, c: &[u64; BT_COUNT], frames: u64) {
    let f = frames.max(1) as f64;
    let twin_total = c[BT_TWIN_WHOLE] + c[BT_TWIN_SUBRESOURCE] + c[BT_TWIN_STENCIL_BUF];
    let twin_mb_per_frame = (c[BT_TWIN_BYTES] as f64 / (1024.0 * 1024.0)) / f;
    tracing::info!(
        frames,
        global_barriers = c[BT_GLOBAL_BARRIERS],
        global_barriers_pf = format_args!("{:.2}", c[BT_GLOBAL_BARRIERS] as f64 / f),
        global_widened_to_common = c[BT_GLOBAL_WIDENED_COMMON],
        global_widened_to_common_pf = format_args!("{:.2}", c[BT_GLOBAL_WIDENED_COMMON] as f64 / f),
        indirect_widen_skipped = c[BT_INDIRECT_WIDEN_SKIPPED],
        indirect_widen_skipped_pf = format_args!("{:.2}", c[BT_INDIRECT_WIDEN_SKIPPED] as f64 / f),
        indirect_widen_applied = c[BT_INDIRECT_WIDEN_APPLIED],
        clamp_before_jit = c[BT_CLAMP_BEFORE_JIT],
        texture_barriers = c[BT_TEXTURE_BARRIERS],
        texture_barriers_pf = format_args!("{:.2}", c[BT_TEXTURE_BARRIERS] as f64 / f),
        depth_twin_copies = twin_total,
        depth_twin_copies_pf = format_args!("{:.2}", twin_total as f64 / f),
        depth_twin_whole = c[BT_TWIN_WHOLE],
        depth_twin_subresource = c[BT_TWIN_SUBRESOURCE],
        depth_twin_stencil_buf = c[BT_TWIN_STENCIL_BUF],
        depth_twin_plane_passes = c[BT_TWIN_PLANE_PASSES],
        depth_twin_mb_pf = format_args!("{:.2}", twin_mb_per_frame),
        barrier_only_lists = c[BT_BARRIER_ONLY_LISTS],
        barrier_only_lists_pf = format_args!("{:.2}", c[BT_BARRIER_ONLY_LISTS] as f64 / f),
        total_closed_lists = c[BT_TOTAL_CLOSED_LISTS],
        "{tag}"
    );
}

/// Called once per second from `host.rs`; emits periodic 5-second per-frame attribution
/// when `LARP_BARRIER_AND_TWIN_STATS=1`.
pub(crate) fn second() {
    if !barrier_and_twin_stats_enabled() {
        return;
    }
    let tick = BT_PERIODIC_SECS.fetch_add(1, Relaxed) + 1;
    if !tick.is_multiple_of(5) {
        return;
    }
    let now_frames = crate::frame::current();
    let now: [u64; BT_COUNT] = BT_STATS.each_ref().map(|c| c.load(Relaxed));
    let mut guard = BT_LAST_SNAP.lock().unwrap_or_else(|e| e.into_inner());
    let delta: [u64; BT_COUNT] = std::array::from_fn(|i| now[i].saturating_sub(guard.0[i]));
    let df = now_frames.saturating_sub(guard.1);
    *guard = (now, now_frames);
    drop(guard);
    if df > 0 {
        log_barrier_and_twin_stats("LARP_BARRIER_AND_TWIN_STATS periodic", &delta, df);
    }
}

pub(crate) fn log_shutdown_summary() {
    if barrier_and_twin_stats_enabled() {
        let tot: [u64; BT_COUNT] = BT_STATS.each_ref().map(|c| c.load(Relaxed));
        let frames = crate::frame::current();
        log_barrier_and_twin_stats("LARP_BARRIER_AND_TWIN_STATS shutdown summary", &tot, frames);
    }
    if !stats_enabled() {
        return;
    }
    let c = stats_snapshot();
    tracing::info!(
        total_enhanced_calls = c[B_TOTAL],
        title_barrier_calls = c[B_TITLE],
        host_barrier_calls = c[B_HOST],
        adjacent_mergeable_calls = c[B_ADJACENT],
        all_buffer_only_calls = c[B_ALLBUF],
        merged_saved_calls = c[B_SAVED],
        dropped_allbuf_calls = c[B_DROPPED_ALLBUF],
        "LARP_BARRIER_STATS shutdown summary"
    );
    for (phase, [total, uav, buf, tex, allbuf]) in collect_top_phase_barriers(15) {
        tracing::info!(
            "  barrier_phase phase={phase} total={total} uav={uav} buf={buf} tex={tex} allbuf={allbuf}"
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BarrierSite {
    Title,
    Host,
}

#[derive(Default)]
pub(crate) struct PendingBarriers {
    globals: Vec<Global>,
    textures: Vec<Texture>,
    queued_calls: u64,
    after_sync: u32,
    compute: bool,
}

#[inline]
fn expand_sync(sync: u32) -> u32 {
    if sync & SYNC_ALL != 0 {
        return u32::MAX;
    }
    let mut expanded = sync;
    // SYNC_DRAW (0x2): INDEX_INPUT | VERTEX | PIXEL | DEPTH_STENCIL | RENDER_TARGET
    if sync & 0x2 != 0 {
        expanded |= 0x4 | 0x8 | 0x10 | 0x20 | 0x40;
    }
    // SYNC_ALL_SHADING (0x1000): VERTEX | PIXEL | COMPUTE | RAYTRACING | NON_PIXEL_SHADING
    if sync & SYNC_ALL_SHADING != 0 {
        expanded |= 0x8 | 0x10 | SYNC_COMPUTE_SHADING | SYNC_RAYTRACING | 0x2000;
    }
    // SYNC_NON_PIXEL_SHADING (0x2000): VERTEX | COMPUTE | RAYTRACING
    if sync & 0x2000 != 0 {
        expanded |= 0x8 | SYNC_COMPUTE_SHADING | SYNC_RAYTRACING;
    }
    expanded
}

// SAFETY: `Texture::resource` borrows a host `ID3D12Resource` held alive by
// `HostList::named` / `HostList::entries` for the lifetime of the recording.
unsafe impl Send for PendingBarriers {}

#[inline]
fn merge_access_flags(a: u32, b: u32) -> u32 {
    if a == ACCESS_NO_ACCESS {
        b
    } else if b == ACCESS_NO_ACCESS {
        a
    } else if a == ACCESS_COMMON || b == ACCESS_COMMON {
        ACCESS_COMMON
    } else {
        a | b
    }
}

pub(crate) fn try_merge_global(a: Global, b: Global, compute: bool) -> Option<Global> {
    if a == b {
        return Some(a);
    }
    if ((a.sync[0] | a.sync[1] | b.sync[0] | b.sync[1]) & SYNC_SPLIT) != 0 {
        return None;
    }
    let candidate = Global {
        sync: [a.sync[0] | b.sync[0], a.sync[1] | b.sync[1]],
        access: [
            merge_access_flags(a.access[0], b.access[0]),
            merge_access_flags(a.access[1], b.access[1]),
        ],
    };
    candidate.global_takes_for(compute).then_some(candidate)
}

impl PendingBarriers {
    pub(crate) fn is_empty(&self) -> bool {
        self.queued_calls == 0
    }

    pub(crate) fn clear(&mut self) {
        self.globals.clear();
        self.textures.clear();
        self.queued_calls = 0;
        self.after_sync = 0;
        self.compute = false;
    }

    pub(crate) fn take_into(&mut self, out_globals: &mut Vec<Global>, out_textures: &mut Vec<Texture>) -> Option<u64> {
        if self.queued_calls == 0 {
            return None;
        }
        let saved = self.queued_calls.saturating_sub(1);
        self.queued_calls = 0;
        self.after_sync = 0;
        self.compute = false;
        out_globals.clear();
        out_textures.clear();
        std::mem::swap(&mut self.globals, out_globals);
        std::mem::swap(&mut self.textures, out_textures);
        Some(saved)
    }

    #[cfg(test)]
    pub(crate) fn take_for_flush(&mut self) -> Option<(Vec<Global>, Vec<Texture>, u64)> {
        let (mut g, mut t) = (Vec::new(), Vec::new());
        self.take_into(&mut g, &mut t).map(|saved| (g, t, saved))
    }

    /// Enqueues `(globals, textures)` into `self`, flushing any prior pending
    /// batch into `(out_globals, out_textures)` when D3D12 semantics require it:
    /// - `SYNC_SPLIT` bypasses merging,
    /// - duplicate `resource` pointer in `D3D12_TEXTURE_BARRIER`,
    /// - barrier chaining (`pending.after_sync` overlaps `incoming_before_sync`),
    /// - or compute-queue mismatch.
    /// Returns `(flushed_saved_count, bypass_direct)`.
    pub(crate) fn enqueue_or_flush_into(
        &mut self,
        globals: &[Global],
        textures: &[Texture],
        compute: bool,
        out_globals: &mut Vec<Global>,
        out_textures: &mut Vec<Texture>,
    ) -> (Option<u64>, bool) {
        let has_split = globals
            .iter()
            .any(|g| (g.sync[0] | g.sync[1]) & SYNC_SPLIT != 0)
            || textures
                .iter()
                .any(|t| (t.sync[0] | t.sync[1]) & SYNC_SPLIT != 0);
        if has_split {
            return (self.take_into(out_globals, out_textures), true);
        }

        let mut flushed = None;
        if !self.is_empty() {
            let incoming_before_sync = globals
                .iter()
                .fold(0u32, |acc, g| acc | expand_sync(g.sync[0]))
                | textures
                    .iter()
                    .fold(0u32, |acc, t| acc | expand_sync(t.sync[0]));
            let chained = (self.after_sync & incoming_before_sync) != 0;
            let resource_collision = textures
                .iter()
                .any(|t| self.textures.iter().any(|p| p.resource == t.resource));
            if self.compute != compute || resource_collision || chained {
                flushed = self.take_into(out_globals, out_textures);
            }
        }

        self.compute = compute;
        for &g in globals {
            self.after_sync |= expand_sync(g.sync[1]);
            let mut merged = false;
            for existing in &mut self.globals {
                if let Some(combined) = try_merge_global(*existing, g, compute) {
                    *existing = combined;
                    merged = true;
                    break;
                }
            }
            if !merged {
                self.globals.push(g);
            }
        }
        for &t in textures {
            self.after_sync |= expand_sync(t.sync[1]);
        }
        self.textures.extend_from_slice(textures);
        self.queued_calls += 1;
        (flushed, false)
    }

    #[cfg(test)]
    pub(crate) fn enqueue_or_flush(
        &mut self,
        globals: &[Global],
        textures: &[Texture],
        compute: bool,
    ) -> (Option<(Vec<Global>, Vec<Texture>, u64)>, bool) {
        let (mut g, mut t) = (Vec::new(), Vec::new());
        let (flushed, bypass) = self.enqueue_or_flush_into(globals, textures, compute, &mut g, &mut t);
        (flushed.map(|saved| (g, t, saved)), bypass)
    }
}

/// Emits a coalesced enhanced barrier batch onto `list7` and updates barrier telemetry.
pub(crate) fn record_coalesced_enhanced(
    list7: &ID3D12GraphicsCommandList7,
    globals: &[Global],
    textures: &[Texture],
    saved: u64,
) {
    if globals.is_empty() && textures.is_empty() {
        return;
    }
    if stats_enabled() {
        BARRIER_STATS[B_TOTAL].fetch_add(1, Relaxed);
        if saved != 0 {
            BARRIER_STATS[B_SAVED].fetch_add(saved, Relaxed);
        }
    }
    if barrier_and_twin_stats_enabled() {
        if !globals.is_empty() {
            BT_STATS[BT_GLOBAL_BARRIERS].fetch_add(globals.len() as u64, Relaxed);
        }
        if !textures.is_empty() {
            BT_STATS[BT_TEXTURE_BARRIERS].fetch_add(textures.len() as u64, Relaxed);
        }
    }
    record(list7, globals, textures);
}

fn emit_enhanced_call(list: &HostList, globals: &[Global], textures: &[Texture], saved: u64) {
    if globals.is_empty() && textures.is_empty() {
        return;
    }
    if track_list_ops() {
        list.has_barrier.store(true, Relaxed);
    }
    let _phase = crate::sparse_time::begin_phase_exact(list, crate::sparse_time::OpCat::Barrier, 0);
    record_coalesced_enhanced(&list.list7, globals, textures, saved);
}

fn submit_enhanced(
    list: &HostList,
    globals: &[Global],
    textures: &[Texture],
    site: BarrierSite,
    is_allbuf: bool,
) {
    if globals.is_empty() && textures.is_empty() {
        return;
    }
    if track_list_ops() {
        list.has_barrier.store(true, Relaxed);
    }
    if stats_enabled() {
        BARRIER_STATS[match site {
            BarrierSite::Title => B_TITLE,
            BarrierSite::Host => B_HOST,
        }]
        .fetch_add(1, Relaxed);
        if list.barrier_since_work.swap(true, Relaxed) {
            BARRIER_STATS[B_ADJACENT].fetch_add(1, Relaxed);
        }
        let (phase_id, _) = crate::cardzones::current_phase();
        record_phase_barrier(phase_id, globals, textures, is_allbuf);
    }
    if crate::list_coalesce::try_defer_enhanced(list, globals, textures) {
        return;
    }
    if crate::list_coalesce::is_fast_mode() {
        crate::list_coalesce::shadow_enhanced(list, globals, textures);
    }
    if !merge_adjacent_enabled() {
        emit_enhanced_call(list, globals, textures, 0);
        return;
    }
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<Global>, Vec<Texture>)> = Default::default();
    }
    SCRATCH.with_borrow_mut(|(out_g, out_t)| {
        let (flushed, bypass) = {
            let mut pending = list.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
            pending.enqueue_or_flush_into(globals, textures, list.is_compute(), out_g, out_t)
        };
        if let Some(saved) = flushed {
            emit_enhanced_call(list, out_g, out_t, saved);
        }
        if bypass {
            emit_enhanced_call(list, globals, textures, 0);
        }
    });
}

#[inline]
pub(crate) fn on_gpu_work(list: &HostList) {
    if crate::list_coalesce::defer_barriers_enabled()
        && !list.has_non_barrier_work.load(Relaxed)
    {
        crate::list_coalesce::flush_deferred_to_list(list);
    }
    if track_list_ops() {
        list.has_non_barrier_work.store(true, Relaxed);
    }
    if stats_enabled() {
        list.barrier_since_work.store(false, Relaxed);
    }
    if merge_adjacent_enabled() {
        flush_pending_barriers(list);
    }
}

#[inline]
pub(crate) fn flush_pending_barriers(list: &HostList) {
    if !merge_adjacent_enabled() {
        return;
    }
    thread_local! {
        static FLUSH_SCRATCH: std::cell::RefCell<(Vec<Global>, Vec<Texture>)> = Default::default();
    }
    FLUSH_SCRATCH.with_borrow_mut(|(out_g, out_t)| {
        let flushed = list
            .pending_barriers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_into(out_g, out_t);
        if let Some(saved) = flushed {
            emit_enhanced_call(list, out_g, out_t, saved);
        }
    });
}

#[inline]
pub(crate) fn clear_pending_barriers(list: &HostList) {
    list.lead_sync.store(false, Relaxed);
    list.unwidened_indirect_barrier.store(false, Relaxed);
    list.clamped_indirect_since_barrier.store(false, Relaxed);
    let had_barrier = if track_list_ops() {
        let had = list.has_barrier.swap(false, Relaxed);
        list.has_non_barrier_work.store(false, Relaxed);
        list.has_opaque_legacy_barrier.store(false, Relaxed);
        had
    } else {
        false
    };
    if stats_enabled() {
        list.barrier_since_work.store(false, Relaxed);
    }
    if crate::list_coalesce::coalesce_barriers_enabled() && had_barrier {
        list.deferred_barriers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    if merge_adjacent_enabled() {
        list.pending_barriers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

#[inline]
pub(crate) fn has_pending_barriers(list: &HostList) -> bool {
    (merge_adjacent_enabled()
        && !list
            .pending_barriers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty())
        || (crate::list_coalesce::defer_barriers_enabled()
            && !list
                .deferred_barriers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty())
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // (GENERIC_READ on the host, [`side`].)
        6 => SHADER | 0x800,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
        31 => SHADER | 0x400 | 0x800,
        // The direct queue's COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    const COUNTERS: usize = 34;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before the dump's copies, {:.1} for pipeline syncs, {:.1} after a \
             clamp; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}


#[cfg(test)]
mod compute_sanitizer_bit_tests {
    use super::*;

    const LEGACY_GRAPHICS_ONLY: [u32; 15] = [
        0x2, 0x4, 0x10, 0x20, 0x80, 0x100, 0x1000, 0x2000, 0x1_0000, 0x2_0000, 0x4_0000, 0x8_0000, 0x20_0000,
        0x80_0000, 0x100_0000,
    ];
    const LEGACY_COMPUTE_LEGAL: [u32; 7] = [0x1, 0x8, 0x40, 0x200, 0x400, 0x800, 0x40_0000];
    const SYNC_LEGAL_ON_COMPUTE: [u32; 11] =
        [0x1, 0x80, 0x100, 0x200, 0x800, 0x1000, 0x2000, 0x4000, 0x8000, 0x80_0000, 0x100_0000];
    const SYNC_GRAPHICS_ONLY: [u32; 7] = [0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x400];
    const ACCESS_LEGAL_ON_COMPUTE: [u32; 8] = [0x2, 0x10, 0x80, 0x200, 0x400, 0x800, 0x4000, 0x8000];
    const LAYOUTS_LEGAL_ON_COMPUTE: [u32; 13] = [0, 1, 3, 6, 7, 8, 24, 25, 26, 27, 28, 29, u32::MAX];

    fn bits() -> impl Iterator<Item = u32> {
        (0..32).map(|b| 1u32 << b)
    }

    #[test]
    fn every_defined_legacy_state_bit_is_classified_and_stripped_exactly() {
        let graphics: u32 = LEGACY_GRAPHICS_ONLY.iter().fold(0, |a, b| a | b);
        for state in LEGACY_GRAPHICS_ONLY {
            assert!(has_graphics_only_legacy_state(state), "{state:#x}");
            assert_eq!(sanitize_compute_legacy_state(state), 0, "{state:#x}");
        }
        for state in LEGACY_COMPUTE_LEGAL {
            assert!(!has_graphics_only_legacy_state(state), "{state:#x}");
            assert_eq!(sanitize_compute_legacy_state(state), state, "{state:#x}");
        }
        for state in bits() {
            let clean = sanitize_compute_legacy_state(state);
            assert_eq!(clean & graphics, 0, "{state:#x}");
            assert!(!has_graphics_only_legacy_state(clean), "{state:#x}");
            assert_eq!(has_graphics_only_legacy_state(state), state & graphics != 0, "{state:#x}");
        }
        let legal: u32 = LEGACY_COMPUTE_LEGAL.iter().fold(0, |a, b| a | b);
        assert_eq!(sanitize_compute_legacy_state(legal | graphics), legal);
    }

    #[test]
    fn every_sync_bit_sanitizes_to_a_non_empty_compute_legal_set() {
        let legal: u32 = SYNC_LEGAL_ON_COMPUTE.iter().fold(0, |a, b| a | b);
        for sync in bits() {
            let out = sanitize_compute_sync(sync);
            assert_ne!(out, SYNC_NONE, "{sync:#x}");
            if sync == SYNC_SPLIT {
                assert_eq!(out, SYNC_SPLIT);
                continue;
            }
            assert_eq!(out & !legal, 0, "{sync:#x} gave {out:#x}");
            if SYNC_LEGAL_ON_COMPUTE.contains(&sync) {
                assert_eq!(out, sync, "{sync:#x}");
            } else {
                assert_eq!(out, SYNC_COMPUTE_SHADING, "{sync:#x}");
            }
        }
        for stage in SYNC_GRAPHICS_ONLY {
            assert_eq!(sanitize_compute_sync(stage | SYNC_COPY), SYNC_COMPUTE_SHADING | SYNC_COPY, "{stage:#x}");
        }
        assert_eq!(sanitize_compute_sync(SYNC_NONE), SYNC_NONE);
        assert_eq!(sanitize_compute_sync(u32::MAX), SYNC_SPLIT);
        assert_eq!(sanitize_compute_sync(u32::MAX & !SYNC_SPLIT), SYNC_ALL);
    }

    #[test]
    fn every_access_bit_keeps_only_compute_legal_access() {
        let legal: u32 = ACCESS_LEGAL_ON_COMPUTE.iter().fold(0, |a, b| a | b);
        for access in bits() {
            let out = sanitize_compute_access(access);
            if access == ACCESS_NO_ACCESS {
                assert_eq!(out, ACCESS_NO_ACCESS);
                continue;
            }
            assert_eq!(out & !legal, 0, "{access:#x} gave {out:#x}");
            let expected = if ACCESS_LEGAL_ON_COMPUTE.contains(&access) { access } else { ACCESS_COMMON };
            assert_eq!(out, expected, "{access:#x}");
        }
        assert_eq!(sanitize_compute_access(ACCESS_COMMON), ACCESS_COMMON);
        assert_eq!(sanitize_compute_access(u32::MAX & !ACCESS_NO_ACCESS), legal);
    }

    #[test]
    fn every_layout_up_to_forty_is_compute_legal_only_where_the_compute_queue_accepts_it() {
        for layout in (0..=40).chain([LAYOUT_UNDEFINED, 0xFFFF]) {
            assert_eq!(
                has_graphics_only_layout(layout),
                !LAYOUTS_LEGAL_ON_COMPUTE.contains(&layout),
                "layout {layout}"
            );
        }
    }
}

#[cfg(test)]
mod w7_compute_tests {
    use super::*;

    #[test]
    fn dropping_subsumed_globals_keeps_exactly_the_uncovered_ones_in_title_order() {
        let a = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        let b = Global { sync: [SYNC_COPY, SYNC_ALL_SHADING], access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] };
        let mut kept = vec![a, b, a, b, a];
        drop_subsumed(&mut kept);
        assert_eq!(kept, vec![a, b]);
        kept.extend([FULL, a]);
        drop_subsumed(&mut kept);
        assert_eq!(kept, vec![FULL]);

        let syncs = [SYNC_NONE, SYNC_ALL, SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING, SYNC_COPY, SYNC_EXECUTE_INDIRECT, SYNC_DEPTH_STENCIL, SYNC_RAYTRACING];
        let accesses = [
            ACCESS_COMMON,
            ACCESS_NO_ACCESS,
            ACCESS_UNORDERED_ACCESS,
            ACCESS_SHADER_RESOURCE,
            ACCESS_COPY_DEST,
            ACCESS_COPY_SOURCE,
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE,
        ];
        let mut seed = 0xd1ce_5eed_0bad_cafeu64;
        let mut pick = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % n
        };
        let mut shrunk = 0;
        for _ in 0..20_000 {
            let n = 1 + pick(7);
            let title: Vec<Global> = (0..n)
                .map(|_| Global {
                    sync: [syncs[pick(syncs.len())], syncs[pick(syncs.len())]],
                    access: [accesses[pick(accesses.len())], accesses[pick(accesses.len())]],
                })
                .collect();
            let mut kept = title.clone();
            drop_subsumed(&mut kept);
            shrunk += usize::from(kept.len() < title.len());
            for g in &title {
                assert!(kept.iter().any(|&k| crate::list_coalesce::global_subsumes(k, *g)), "{g:?} lost from {title:?} -> {kept:?}");
            }
            for (i, x) in kept.iter().enumerate() {
                for (j, y) in kept.iter().enumerate() {
                    assert!(i == j || !crate::list_coalesce::global_subsumes(*x, *y), "{kept:?} still holds a covered entry");
                }
            }
            let mut rest = kept.iter().peekable();
            for g in &title {
                if rest.peek() == Some(&g) {
                    rest.next();
                }
            }
            assert!(rest.next().is_none(), "{kept:?} is not in the order of {title:?}");
        }
        assert!(shrunk > 2_000, "{shrunk}");
    }

    fn buffer(sync: [u32; 2], access: [u32; 2]) -> BufferRecord {
        BufferRecord {
            sync,
            access,
            resource: 0,
            offset: 0,
            size: u64::MAX,
        }
    }

    #[test]
    fn compute_barrier_sanitizers_strip_all_graphics_bits() {
        assert_eq!(sanitize_compute_sync(SYNC_NONE), SYNC_NONE);
        assert_eq!(sanitize_compute_sync(SYNC_ALL), SYNC_ALL);
        assert_eq!(sanitize_compute_sync(SYNC_ALL | 0x10), SYNC_ALL);
        assert_eq!(sanitize_compute_sync(SYNC_SPLIT), SYNC_SPLIT);
        assert_eq!(sanitize_compute_sync(SYNC_ALL | SYNC_SPLIT), SYNC_SPLIT);
        assert_eq!(sanitize_compute_sync(SYNC_ALL_SHADING), SYNC_ALL_SHADING);
        assert_eq!(sanitize_compute_sync(0x2000), 0x2000);
        assert_eq!(sanitize_compute_sync(0x2 | SYNC_COPY), SYNC_COMPUTE_SHADING | SYNC_COPY);
        assert_eq!(sanitize_compute_sync(0x10 | 0x40), SYNC_COMPUTE_SHADING);
        assert_eq!(
            sanitize_compute_sync(SYNC_COMPUTE_SHADING | 0x10 | SYNC_COPY),
            SYNC_COMPUTE_SHADING | SYNC_COPY
        );

        assert_eq!(sanitize_compute_access(ACCESS_COMMON), ACCESS_COMMON);
        assert_eq!(sanitize_compute_access(ACCESS_NO_ACCESS), ACCESS_NO_ACCESS);
        assert_eq!(
            sanitize_compute_access(0x1 | 0x4 | 0x8 | ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | 0x1_0000),
            ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS
        );
        assert_eq!(
            clamp_texture_access_to_layout(27, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE),
            ACCESS_SHADER_RESOURCE
        );
        assert_eq!(
            clamp_texture_access_to_layout(28, ACCESS_COPY_SOURCE | ACCESS_COPY_DEST),
            ACCESS_COPY_SOURCE
        );
        assert_eq!(
            clamp_texture_access_to_layout(29, ACCESS_COPY_SOURCE | ACCESS_COPY_DEST),
            ACCESS_COPY_DEST
        );
        assert!(has_graphics_only_layout(side(LAYOUT_DIRECT_GENERIC_READ, ACCESS_COMMON, SYNC_ALL, false).0));
        assert!(!has_graphics_only_layout(side(LAYOUT_DISPLAYED, ACCESS_COMMON, SYNC_ALL, false).0));
    }

    #[test]
    fn compute_legacy_state_sanitizer_strips_graphics_states() {
        const GENERIC_READ: u32 = 0x1 | 0x2 | 0x40 | 0x80 | 0x200 | 0x800;
        assert!(has_graphics_only_legacy_state(GENERIC_READ));
        assert!(has_graphics_only_legacy_state(0x4));
        assert!(has_graphics_only_legacy_state(0x10));
        assert!(has_graphics_only_legacy_state(0x20));
        assert!(has_graphics_only_legacy_state(0x80));
        let clean = sanitize_compute_legacy_state(GENERIC_READ);
        assert!(!has_graphics_only_legacy_state(clean));
        assert_eq!(clean, 0x1 | 0x40 | 0x200 | 0x800);
    }

    #[test]
    fn compute_global_barriers_and_waits_never_emit_graphics_sync_or_access() {
        let copy_before = Wait::CopyBefore.global().sanitize_for_compute();
        assert_eq!(copy_before.sync, [SYNC_ALL, SYNC_COPY]);
        assert_eq!(copy_before.access, [ACCESS_COMMON, ACCESS_COMMON]);

        let mut read = Read::default();
        let raw = buffer([SYNC_ALL_SHADING, 0x10], [ACCESS_UNORDERED_ACCESS, 0x8]);
        let group = Group { kind: GROUP_BUFFER, count: 1, records: std::ptr::from_ref(&raw).cast() };
        super::read(1, std::ptr::from_ref(&group).cast(), &mut read, true);
        read.widen();
        read.host_access(true);
        assert_eq!(read.kept.len(), 1);
        assert_eq!(read.kept[0].sync, [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING]);
        assert_eq!(read.kept[0].access, [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]);
        assert_eq!(FULL.sanitize_for_compute(), FULL);
        assert_eq!(sanitize_compute_layout(LAYOUT_UNORDERED_ACCESS), LAYOUT_UNORDERED_ACCESS);
        assert_eq!(
            clamp_texture_access_to_layout(LAYOUT_GENERIC_READ, sanitize_compute_access(ACCESS_SHADER_RESOURCE | 0x8)),
            ACCESS_SHADER_RESOURCE
        );
        assert_eq!(
            clamp_texture_access_to_layout(LAYOUT_UNORDERED_ACCESS, sanitize_compute_access(ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS)),
            ACCESS_UNORDERED_ACCESS
        );

        let g_split = Global { sync: [SYNC_ALL_SHADING, SYNC_SPLIT], access: [ACCESS_COMMON, ACCESS_COMMON] };
        assert!(!g_split.known());
        let mut split_read = Read::default();
        let raw_split = buffer([SYNC_ALL_SHADING, SYNC_SPLIT], [ACCESS_COMMON, ACCESS_COMMON]);
        let g0 = Group { kind: 0, count: 1, records: std::ptr::from_ref(&raw_split).cast() };
        super::read(1, std::ptr::from_ref(&g0).cast(), &mut split_read, true);
        assert_eq!(split_read.kept, vec![FULL]);
        assert!(has_graphics_only_layout(30));
        assert!(has_graphics_only_layout(35));

        assert_eq!(
            sanitize_compute_side((LAYOUT_UNDEFINED, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING)),
            (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_ALL_SHADING)
        );
        assert_eq!(
            sanitize_compute_side((LAYOUT_COMMON, ACCESS_SHADER_RESOURCE, SYNC_NONE)),
            (LAYOUT_COMMON, ACCESS_NO_ACCESS, SYNC_NONE)
        );

        // Graphics-only access bits stripped to 0 on non-COMMON compute layouts must NOT emit
        // illegal ACCESS_COMMON (0); they must clamp to the layout's legal compute access mask.
        assert_eq!(
            sanitize_compute_side((LAYOUT_GENERIC_READ, 0x40 /* DEPTH_STENCIL_READ */, 0x20 /* DEPTH_STENCIL */)),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING)
        );
        assert_eq!(
            sanitize_compute_side((LAYOUT_UNORDERED_ACCESS, ACCESS_COMMON, SYNC_COMPUTE_SHADING)),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING)
        );
        assert_eq!(
            sanitize_compute_side((LAYOUT_SHADER_RESOURCE, ACCESS_COPY_DEST, SYNC_COPY)),
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_COPY)
        );
        assert_eq!(
            sanitize_compute_side((LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL)),
            (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL)
        );
        // Video legacy states must be rejected on COMPUTE lists.
        assert!(has_graphics_only_legacy_state(0x1_0000));
        assert!(has_graphics_only_legacy_state(0x80_0000));
        assert!(!has_graphics_only_legacy_state(0x40 | 0x8 | 0x400 | 0x800));
    }

    #[test]
    fn skip_unclamped_widen_requires_both_flags_and_no_clamp_since_barrier() {
        assert!(!should_skip_indirect_widen(false, true, false));
        assert!(!should_skip_indirect_widen(true, false, false));
        assert!(!should_skip_indirect_widen(true, true, true));
        assert!(should_skip_indirect_widen(true, true, false));

        let mut r = Read::default();
        r.kept.push(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        });
        assert_eq!(r.count_widenable(), 1);
        // Skipping leaves narrow EXECUTE_INDIRECT / INDIRECT_ARGUMENT untouched.
        assert_eq!(r.kept[0].sync[1], SYNC_EXECUTE_INDIRECT);
        assert_eq!(r.kept[0].access[1], ACCESS_INDIRECT_ARGUMENT);
        r.widen();
        assert_eq!(r.widened, 1);
        assert_eq!(r.kept[0].sync[1], SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING);
        assert_eq!(r.kept[0].access[1], ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE);
    }

    #[test]
    fn adjacent_barrier_merge_respects_no_access_global_compat_and_duplicate_textures() {
        // NO_ACCESS must never leak 0x8000_0000 when combined with real access bits.
        assert_eq!(merge_access_flags(ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE), ACCESS_SHADER_RESOURCE);
        assert_eq!(merge_access_flags(ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS), ACCESS_SHADER_RESOURCE);
        assert_eq!(merge_access_flags(ACCESS_NO_ACCESS, ACCESS_NO_ACCESS), ACCESS_NO_ACCESS);
        assert_eq!(merge_access_flags(ACCESS_COMMON, ACCESS_UNORDERED_ACCESS), ACCESS_COMMON);

        let mut pending = PendingBarriers::default();
        // Two compatible unchained global barriers (after=COPY, before=COMPUTE/ALL_SHADING) coalesce into 1 entry.
        let g1 = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g2 = Global {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
        };
        assert!(pending.enqueue_or_flush(&[g1], &[], false).0.is_none());
        assert!(pending.enqueue_or_flush(&[g2], &[], false).0.is_none());
        assert_eq!(pending.globals.len(), 1);
        assert_eq!(pending.globals[0].sync, [SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING, SYNC_COPY]);
        assert_eq!(
            pending.globals[0].access,
            [ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE]
        );

        // Incompatible global (RENDER_TARGET) with unchained before-sync (0x10=PIXEL, after=0x40=RT) stays separate inside the same single Barrier() call.
        let g_rt = Global {
            sync: [0x10, 0x40],
            access: [0x8, 0x8],
        };
        assert!(pending.enqueue_or_flush(&[g_rt], &[], false).0.is_none());
        assert_eq!(pending.globals.len(), 2);

        let (fg, ft, saved) = pending.take_for_flush().unwrap();
        assert_eq!(fg.len(), 2);
        assert!(ft.is_empty());
        assert_eq!(saved, 2); // 3 queued calls -> 1 call => 2 saved

        // Chained barrier test (chained-barrier regression): DRAW->COMPUTE followed by COMPUTE->COPY MUST flush first!
        let tex_chain_a = Texture {
            sync: [0x2, SYNC_COMPUTE_SHADING],
            access: [0x8, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: 0x3000 as *mut _,
            sub: WHOLE,
            flags: 0,
        };
        let g_chain_b = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        assert!(pending.enqueue_or_flush(&[], &[tex_chain_a], false).0.is_none());
        let (flushed_chain, _) = pending.enqueue_or_flush(&[g_chain_b], &[], false);
        assert!(flushed_chain.is_some(), "chained DRAW->COMPUTE then COMPUTE->COPY must flush first");
        assert!(pending.take_for_flush().is_some());

        // Composite sync bit chaining: ALL_SHADING->PIXEL followed by DRAW->COPY MUST flush first!
        let g_comp_a = Global {
            sync: [SYNC_ALL_SHADING, 0x10],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g_comp_b = Global {
            sync: [0x2, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
        };
        assert!(pending.enqueue_or_flush(&[g_comp_a], &[], false).0.is_none());
        let (flushed_comp, _) = pending.enqueue_or_flush(&[g_comp_b], &[], false);
        assert!(flushed_comp.is_some(), "composite DRAW covers PIXEL so chained calls must flush");
        assert!(pending.take_for_flush().is_some());

        // Texture collision on same resource_ptr (even with disjoint syncs) flushes pending batch first!
        let tex_a = Texture {
            sync: [0x8, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE],
            resource: 0x1000 as *mut _,
            sub: WHOLE,
            flags: 0,
        };
        let tex_b = Texture {
            resource: 0x2000 as *mut _,
            ..tex_a
        };
        assert!(pending.enqueue_or_flush(&[], &[tex_a], false).0.is_none());
        assert!(pending.enqueue_or_flush(&[], &[tex_b], false).0.is_none());
        let (flushed, bypass) = pending.enqueue_or_flush(&[], &[tex_a], false);
        assert!(!bypass);
        let (_, flushed_tex, saved_tex) = flushed.expect("duplicate texture ptr must flush first");
        assert_eq!(flushed_tex.len(), 2);
        assert_eq!(saved_tex, 1);
        let (_, rem_tex, rem_saved) = pending.take_for_flush().unwrap();
        assert_eq!(rem_tex.len(), 1);
        assert_eq!(rem_saved, 0);

        // SYNC_SPLIT flushes pending and bypasses coalescing.
        assert!(pending.enqueue_or_flush(&[g1], &[], false).0.is_none());
        let split = Global { sync: [SYNC_ALL_SHADING, SYNC_SPLIT], access: [ACCESS_COMMON, ACCESS_COMMON] };
        let (flushed, bypass) = pending.enqueue_or_flush(&[split], &[], false);
        assert!(bypass);
        assert!(flushed.is_some());
        assert!(pending.is_empty());
    }

    #[test]
    fn phase_barrier_classification_and_top_ranking() {
        let uav_g = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        let buf_g = Global {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        let tex_uav = Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            resource: 0x1000 as *mut _,
            sub: WHOLE,
            flags: 0,
        };
        let tex_srv = Texture {
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
            ..tex_uav
        };
        assert!(has_uav_barrier(&[uav_g], &[]));
        assert!(!has_uav_barrier(&[buf_g], &[]));
        assert!(has_uav_barrier(&[], &[tex_uav]));
        assert!(!has_uav_barrier(&[], &[tex_srv]));

        record_phase_barrier(Some(250), &[uav_g], &[], true);
        record_phase_barrier(Some(251), &[buf_g], &[], false);
        record_phase_barrier(Some(251), &[], &[tex_uav], false);
        let rows = collect_top_phase_barriers(usize::MAX);
        let p250 = rows.iter().find(|r| r.0 == "250").expect("phase 250 recorded");
        let p251 = rows.iter().find(|r| r.0 == "251").expect("phase 251 recorded");
        assert!(p250.1[0] >= 1 && p250.1[1] >= 1 && p250.1[2] >= 1 && p250.1[4] >= 1);
        assert!(p251.1[0] >= 2 && p251.1[1] >= 1 && p251.1[2] >= 1 && p251.1[3] >= 1);
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} should allow COPY_SOURCE");
        }
        for layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be bracketed before COPY_SOURCE");
        }
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        // 4 mips x 3 array slices x 1 plane (12 subresources total)
        let shape = [4, 3, 1];
        let mip2_slice0 = 2; // mip 2, slice 0
        let mip1_slice2 = 1 + 2 * 4; // mip 1, slice 2 => flattened index 9

        let entries = [
            (WHOLE, LAYOUT_SHADER_RESOURCE),
            ([mip2_slice0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            ([1, 2, 1, 2, 0, 1], LAYOUT_UNORDERED_ACCESS),
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
        ];

        let rt_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip2_slice0).unwrap();
        assert_eq!(rt_layout, LAYOUT_RENDER_TARGET);
        assert!(!holds(rt_layout, ACCESS_COPY_SOURCE));

        let uav_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip1_slice2).unwrap();
        assert_eq!(uav_layout, LAYOUT_UNORDERED_ACCESS);
        assert!(!holds(uav_layout, ACCESS_COPY_SOURCE));

        let copy_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0).unwrap();
        assert_eq!(copy_layout, LAYOUT_COPY_SOURCE);
        assert!(holds(copy_layout, ACCESS_COPY_SOURCE));

        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 12), None);
    }

    #[test]
    fn l4_skip_reads_and_l5_dedup_compose_cleanly_in_title_groups() {
        const SYNC_PIXEL: u32 = 0x10;
        const SYNC_COMPUTE: u32 = 0x80;
        let mk_tex = |ptr: usize, sync: [u32; 2], access: [u32; 2], layout: [u32; 2], flags: u32| Texture {
            sync,
            access,
            layout,
            resource: ptr as *mut core::ffi::c_void,
            sub: WHOLE,
            flags,
        };

        let g_read = Global {
            sync: [SYNC_PIXEL, SYNC_PIXEL],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
        };
        let g_write_same_sync = Global {
            sync: [SYNC_PIXEL, SYNC_PIXEL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g_split = Global {
            sync: [SYNC_COMPUTE, SYNC_SPLIT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        };

        // 1. Both L4 LARP_BARRIER_SKIP_READS and L5.3 LARP_DEDUP_BARRIER_CALL enabled (!orders_indirect):
        // - Duplicate pure read-to-read globals collapse and are dropped.
        let mut pure_reads = vec![g_read, g_read];
        let mut textures = vec![
            // Read-to-read same-layout texture -> dropped by L4 skip_reads
            mk_tex(0x1000, [SYNC_PIXEL, SYNC_PIXEL], [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 0),
            // Strict SYNC_NONE same-layout flag-0 no-op texture -> kept by L4 (NO_ACCESS not read), dropped by L5.3 dedup
            mk_tex(0x2000, [SYNC_NONE, SYNC_NONE], [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 0),
            // Layout transition -> MUST be kept by both
            mk_tex(0x3000, [SYNC_NONE, SYNC_NONE], [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], [LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS], 0),
            // UAV->UAV texture barrier -> MUST be kept by both
            mk_tex(0x4000, [SYNC_COMPUTE, SYNC_COMPUTE], [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS], [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS], 0),
            // DISCARD flag -> MUST be kept by both
            mk_tex(0x5000, [SYNC_NONE, SYNC_NONE], [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 1),
        ];
        crate::list_coalesce::dedup_globals_in_place(&mut pure_reads, false);
        filter_post_stated_title_barriers(&mut pure_reads, &mut textures, false, true, true);
        assert!(pure_reads.is_empty(), "pure read-to-read globals must be dropped when both L4+L5.3 are active");
        assert_eq!(textures.len(), 3, "only layout-change, UAV->UAV, and DISCARD textures must remain");
        assert_eq!(textures[0].resource as usize, 0x3000);
        assert_eq!(textures[1].resource as usize, 0x4000);
        assert_eq!(textures[2].resource as usize, 0x5000);

        // 2. Same-sync read + write global: L5.3 merges into [SRV|UAV, SRV]; L4 MUST keep because UAV is a write bit.
        let mut mixed_globals = vec![g_read, g_write_same_sync, g_split];
        let mut empty_tex = Vec::new();
        crate::list_coalesce::dedup_globals_in_place(&mut mixed_globals, false);
        filter_post_stated_title_barriers(&mut mixed_globals, &mut empty_tex, false, true, true);
        assert_eq!(mixed_globals.len(), 2);
        assert_eq!(
            mixed_globals[0],
            Global {
                sync: [SYNC_PIXEL, SYNC_PIXEL],
                access: [ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            }
        );
        assert_eq!(mixed_globals[1], g_split);

        // 3. orders_indirect=true: L4 skip_reads MUST stand down while L5.3 dedup + no-op drop still apply safely.
        let mut indirect_globals = vec![g_read, g_read];
        let mut indirect_tex = vec![
            mk_tex(0x1000, [SYNC_PIXEL, SYNC_PIXEL], [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 0),
            mk_tex(0x2000, [SYNC_NONE, SYNC_NONE], [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 0),
        ];
        crate::list_coalesce::dedup_globals_in_place(&mut indirect_globals, false);
        filter_post_stated_title_barriers(&mut indirect_globals, &mut indirect_tex, true, true, true);
        assert_eq!(indirect_globals, vec![g_read]);
        assert_eq!(indirect_tex.len(), 1);
        assert_eq!(indirect_tex[0].resource as usize, 0x1000);

        // 4. Default-OFF parity: neither filter drops anything when both toggles are false.
        let mut off_globals = vec![g_read];
        let mut off_tex = vec![
            mk_tex(0x1000, [SYNC_PIXEL, SYNC_PIXEL], [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 0),
            mk_tex(0x2000, [SYNC_NONE, SYNC_NONE], [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS], [LAYOUT_SHADER_RESOURCE, LAYOUT_SHADER_RESOURCE], 0),
        ];
        filter_post_stated_title_barriers(&mut off_globals, &mut off_tex, false, false, false);
        assert_eq!(off_globals.len(), 1);
        assert_eq!(off_tex.len(), 2);
    }
}
