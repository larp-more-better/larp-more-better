//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (DLSS-G's `DLSSG.HUDLess`, FSR's
//! `hudless`): where the interface is drawn into the texture the title
//! presents by one triangle of the interface composite, the texture as it
//! is before that draw is copied into one of our textures in front of it,
//! and the present after the list's submission tags the frame with the
//! copy. Mirrors Streamline hudless capture.
//!
//! A copy is recorded by [`before_target_draw`], called from
//! `crate::draw` before a draw into a single colour target with no
//! depth, while frame generation is on ([`wanted`]): the target is one
//! the title presents ([`SHOWN`]) and the draw is the title's interface
//! composite ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle, one
//! instance). One copy a list ([`crate::host::HostList::hudless`]); a
//! list that recorded one has it taken at its submission
//! ([`submitted`], from `crate::host`), and the present of its target
//! ([`presented`], from `crate::dlssfg`) takes the first copy submitted
//! for it since the target's last present.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the
/// frame's colour, the frame's last draw into the texture it presents.
/// The hashes are the shaders' content hashes (`pipeline.rs` `Shader::hash`,
/// blake3's first 16 hex digits).
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

static WANTED: AtomicBool = AtomicBool::new(false);

/// The draw path only reads the cached capture state.
#[inline]
pub(crate) fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Called at startup and when FG requests, running counts, or the proxy change.
pub(crate) fn update_wanted() {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Only these infrequent updates take a lock. Read live inputs under it so
    // an older update cannot publish a stale snapshot over a newer one.
    static UPDATE: Mutex<()> = Mutex::new(());
    let _update = lock(&UPDATE);
    let off = *OFF.get_or_init(|| {
        let off = std::env::var("LARP_FG_HUDLESS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("hudless: LARP_FG_HUDLESS=0, interface capture off");
        }
        off
    });
    let needed = hudless_needed(
        off,
        crate::dlssfg::generated_each(),
        crate::slfg::live(),
        crate::dlssfg::skodar_asked() && crate::skodar::ready(),
        crate::dlssfg::asked_count(),
        crate::framewarp::wanted(),
    );
    WANTED.store(needed, Ordering::Relaxed);
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
struct Copied {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: Arc<ID3D12Resource>,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The textures the copies go to in turn (a present reads one while later
/// lists may already be recorded), with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: Vec<Arc<ID3D12Resource>>,
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture.
static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the card's time in the copy [`before_target_draw`] records goes
/// under (`crate::cardzones`): the draw behind it takes a mark of its own.
pub(crate) const CARD_COPY: &str =
    "layer: frame generation's copy of the colour without the interface";

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`:
/// one triangle, one instance), the target as it is now, the frame
/// without the interface, is copied into a texture of ours, recorded into
/// `list` in front of the draw; the present after the list's submission
/// takes it as the colour without the interface. One copy a list. Other
/// pipelines that draw into a presented texture are named in the log once
/// each with their shader hashes: the interface is in the copy if one of
/// them draws it before the composite, and the hashes say whether the
/// composite's are [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(list: &HostList, target: This, pipeline: &HostPipeline, triangle: bool) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    let composite =
        triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN_FULL: AtomicBool = AtomicBool::new(false);
        if !SEEN_FULL.load(Ordering::Relaxed) {
            static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
            let key = std::ptr::from_ref(pipeline) as usize;
            let mut seen = lock(&SEEN);
            if seen.len() < 24 {
                if !seen.contains(&key) {
                    seen.push(key);
                    let hashes: Vec<&str> = pipeline.stages.iter().map(|s| s.shader.hash.as_str()).collect();
                    tracing::info!(
                        pipeline = %pipeline.name,
                        state = %pipeline.state,
                        triangle,
                        hashes = ?hashes,
                        after_the_copy_in_its_list = list.hudless() != 0,
                        "frame generation: this pipeline draws into the texture the title presents (the scene's \
                         composite does; an interface drawn here before the interface composite would be in the \
                         colour without the interface)"
                    );
                }
                if seen.len() >= 24 {
                    SEEN_FULL.store(true, Ordering::Relaxed);
                }
            } else {
                SEEN_FULL.store(true, Ordering::Relaxed);
            }
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let id = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    // The target's host copy and the layout it is in at this point of the
    // list's recording: the copy's barriers bracket from and back to it.
    let Some(host_texture) = crate::resource::host_copy(target) else { return };
    let Some(layout) = list.layout_now(&host_texture) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource; no colour without \
                 the interface is copied for it (said once)"
            );
        }
        return;
    };
    let Some(copy) = hudless_texture(texture, id) else { return };
    // The title's barriers still buffered lead to `layout`: they come first.
    crate::barriers::flush(list);
    crate::cardzones::own(list, CARD_COPY);
    // To a layout that holds the copy's read, the copy, back to the layout
    // the draw's own preparation finds it in.
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    list.mark_work();
    crate::barriers::record_textures7(&list.list7, std::slice::from_ref(&to));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(copy.as_ref(), texture) };
    crate::barriers::record_textures7(&list.list7, std::slice::from_ref(&back));
    list.hold(Box::new(copy.clone()));
    // The host copy outlives the title's release of its resource until the
    // list has run.
    list.hold(Box::new(host_texture));
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state,
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
}

/// One of the capture textures the colour without the interface is copied to
/// (the first of them, from `id` on, that no pending or submitted copy
/// still names), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown, or all four
/// are in use.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<Arc<ID3D12Resource>> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut slot = lock(&HUD_TEXTURES);
    if slot.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
        let mut ours = desc;
        ours.Format = format;
        ours.Flags = D3D12_RESOURCE_FLAG_NONE;
        ours.Alignment = 0;
        let count = if crate::framewarp::wanted() { 6 } else { 4 };
        let textures = (0..count)
            .map(|_| crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST).map(Arc::new))
            .collect::<Option<Vec<_>>>()?;
        *slot = Some(HudlessTextures { size, format: format.0, textures });
    }
    let textures = &slot.as_ref()?.textures;
    // Recording, GPU submission, and tagging each keep a lease on the slot.
    for i in 0..textures.len() {
        let pick = (id as usize + i) % textures.len();
        if Arc::strong_count(&textures[pick]) == 1 {
            return Some(textures[pick].clone());
        }
    }
    HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
    None
}

pub(crate) fn discarded(id: u64) {
    if id != 0 {
        lock(&HUD_PENDING).retain(|copy| copy.id != id);
    }
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. Called for every
/// present, frame generation or not: a copy is never left for a later
/// frame's present to take.
pub(crate) fn presented(shown: &ID3D12Resource) -> Option<Arc<ID3D12Resource>> {
    if !wanted() {
        return None;
    }
    let shown_addr = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_addr) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()].store(shown_addr, Ordering::Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted.iter().position(|c| c.target == shown_addr).map(|i| submitted.remove(i));
    submitted.retain(|c| c.target != shown_addr);
    if first.is_some() {
        HUD_COUNTS[HUD_TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if wanted() {
        HUD_COUNTS[HUD_MISSING].fetch_add(1, Ordering::Relaxed);
    }
    // Every ten seconds: where the copies stand.
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut report = lock(&REPORT);
    let now = std::time::Instant::now();
    if report.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(10)) {
        *report = Some(now);
        drop(report);
        let take = |n: usize| HUD_COUNTS[n].swap(0, Ordering::Relaxed);
        let (copies, tagged, missing) = (take(HUD_COPIES), take(HUD_TAGGED), take(HUD_MISSING));
        let (composites, again, others, busy) = (take(HUD_COMPOSITES), take(HUD_AGAIN), take(HUD_OTHERS), take(HUD_BUSY));
        crate::pacing::unpaced!(
            debug,
            copies,
            tagged,
            missing,
            composites,
            again,
            others,
            busy,
            "frame generation: hudless copies, last ten seconds"
        );
    }
    first.map(|c| c.texture)
}

#[inline]
fn hudless_needed(
    off: bool,
    generated_each: u32,
    slfg_live: bool,
    skodar_active: bool,
    asked_count: u32,
    framewarp_wanted: bool,
) -> bool {
    !off && (generated_each != 0
        || ((slfg_live || skodar_active) && asked_count != 0)
        || framewarp_wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_records_the_barriers_still_buffered_on_its_list() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no D3D12 host with enhanced barriers here");
            return;
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut target: This = std::ptr::null();
        let made = crate::resource::create_committed(
            std::ptr::null(),
            std::ptr::from_ref(&heap).cast(),
            0,
            std::ptr::from_ref(&desc).cast(),
            D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32,
            std::ptr::null(),
            &crate::resource::PAGEABLE_IIDS[0],
            &mut target,
        );
        assert_eq!(made, crate::object::S_OK);
        // SAFETY: the title's interface just made, with its one reference.
        let _owner = unsafe { windows::core::IUnknown::from_raw(target.cast_mut().cast()) };
        let shown = crate::resource::host_resource(target).expect("host texture").as_raw() as usize;
        SHOWN[0].store(shown, Ordering::Relaxed);

        let composite = crate::pipeline::test_pipeline_of_hashes(&INTERFACE_COMPOSITE);
        let list = host.new_list().expect("a host list");
        let buffered = || list.has_pending_barriers.load(Ordering::Relaxed);
        crate::barriers::defer_rt_post_barrier(&list, &[], false);
        before_target_draw(&list, target, &composite, false);
        assert!(buffered() && list.hudless() == 0, "no copy for another draw");
        before_target_draw(&list, target, &composite, true);
        assert_ne!(list.hudless(), 0, "the copy was recorded");
        assert!(!buffered(), "the copy left a barrier buffered, to land behind it");
        // SAFETY: an open list: what was recorded is valid.
        unsafe { list.list.Close() }.expect("the list closes");

        discarded(list.take_hudless());
        SHOWN[0].store(0, Ordering::Relaxed);
    }

    #[test]
    fn hudless_needed_enables_capture_for_skodar_first_frame_and_respects_off() {
        // Skodar ready + FG requested enables HUDLess before generated_each becomes non-zero.
        assert!(hudless_needed(false, 0, false, true, 1, false));
        // Skodar ready with asked_count == 0 keeps HUDLess off.
        assert!(!hudless_needed(false, 0, false, true, 0, false));
        // Streamline live + asked_count > 0 enables HUDLess.
        assert!(hudless_needed(false, 0, true, false, 2, false));
        // Frame Warp enables HUDLess even with FG off.
        assert!(hudless_needed(false, 0, false, false, 0, true));
        // Explicit LARP_FG_HUDLESS=0 override always disables capture.
        assert!(!hudless_needed(true, 2, true, true, 2, true));
    }
}
