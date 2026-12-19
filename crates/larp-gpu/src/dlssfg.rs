//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, or AMD's FSR frame
//! generation ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one to five: 2x to 6x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to five, FSR one); off until
//! asked. Unless one is named, DLSS generates where NGX offers frame
//! generation, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! DittoSR's generator ([`Generator::Ditto`]) is the FSR path
//! ([`crate::fsrfg`]) on DittoSR's runtime ([`crate::ffx::Library::Ditto`]),
//! one frame to each of the title's. It is named, never the default.
//!
//! DLSS's feature is NGX's frame generation, made and evaluated through the
//! same core the upscaler uses ([`crate::dlss`]); nothing of NVIDIA's is
//! linked. FSR's context is made and driven through AMD's runtime
//! ([`crate::ffx`]). Both write into the same pictures of ours, and need
//! the same three things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! At a present the frames between the last picture and this one are
//! generated on a list of ours. The first can be shown at once if the
//! previous real picture already had its slot. Our [`pacer`] shows the
//! rest, including the title's own picture, at even steps.
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the feature, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew.
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12CommandList, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::dlss::{Map, Params, init_result_text, result_text, succeeded};
use crate::framewarp;
use crate::host::{Host, HostList, transition};
use crate::object::This;

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// The most frames generated to one of the title's (a 6x rate).
const MOST_GENERATED: u32 = 5;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
pub(crate) const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    /// The layer's own, from the title's motion vectors ([`crate::mvfg`]).
    Mvfg,
    /// DittoSR's, through its runtime, on the same path as AMD's.
    Ditto,
    /// Streamline drives the generated frames and its swap chain presents them.
    Skodar,
}

impl Generator {
    const ALL: [Generator; 5] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg, Generator::Ditto, Generator::Skodar];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
            Generator::Ditto => "DittoSR",
            Generator::Skodar => "Skodar",
        }
    }

    /// The FidelityFX runtime of a generator on the FSR path.
    fn library(self) -> crate::ffx::Library {
        match self {
            Generator::Ditto => crate::ffx::Library::Ditto,
            _ => crate::ffx::Library::Amd,
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 MVFG,
/// 4 DittoSR, 5 Skodar, 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the raw hardware/driver most frames
/// each generates to one of the title's, or why it is not there.
/// (`crate::mfg::effective_max_generated` is applied dynamically so late
/// `nvngx_dlssg.dll` loads on Ada/Blackwell are never frozen at 2x.)
static OFFERED: [OnceLock<Result<u32, String>>; 5] = [const { OnceLock::new() }; 5];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 5] = [const { OnceLock::new() }; 5];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    if generator == Generator::Skodar {
        if !crate::dlss::on() {
            return Err(NO_UPSCALER.to_owned());
        }
        return crate::skodar::offered().map(|most| most.clamp(1, MOST_GENERATED));
    }
    let raw = OFFERED[generator.index()].get().cloned().unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))?;
    Ok(match generator {
        Generator::Dlss => crate::mfg::effective_max_generated(raw).clamp(1, MOST_GENERATED),
        _ => raw,
    })
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 => Generator::Mvfg,
        4 => Generator::Ditto,
        5 if !framewarp::wanted() => Generator::Skodar,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, an old driver, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    let count = count.min(MOST_GENERATED);
    if ASKED.swap(count, Relaxed) != count {
        crate::hudless::update_wanted();
    }
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 MVFG, 4 DittoSR, 5 Skodar; `None`: the
/// default, DLSS where it can generate, else FSR), from any thread at any
/// time; taken at the title's next present.
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=5)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// Skodar owns the swap chain and must be selected before device creation.
pub fn skodar_asked() -> bool {
    ASKED_GENERATOR.load(Relaxed) == Generator::Skodar as u32 + 1 && !framewarp::wanted()
}

pub(crate) const SKODAR_BUFFERS: u32 = 3;

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::xefg::presents() {
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen at startup); these entries count in a run without it.")
            }
            None => "Intel XeSS frame generation is on (chosen at startup), waiting for the upscaler's frames; these entries count in a run without it.".to_owned(),
        };
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    if let Some(said) = crate::slfg::status() {
        return said;
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return larp_core::i18n::format("status.not_there", &[&why]),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return larp_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        larp_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => larp_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)]),
            Generator::Fsr => larp_core::i18n::format("status.fg_fsr_active", &[&count, &(count + 1), &fsr_version()]),
            Generator::Mvfg => larp_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)]),
            Generator::Ditto => larp_core::i18n::format("status.fg_ditto_active", &[&count, &(count + 1)]),
            Generator::Skodar => format!("Skodar {}x (Streamline swap chain)", count + 1),
        }
    };
    if asked > most {
        said.push(' ');
        said.push_str(&larp_core::i18n::format("status.fg_most", &[&(most + 1)]));
    }
    if generator == Generator::Dlss
        && let Some(note) = crate::mfg::status_note()
    {
        said.push(' ');
        said.push_str(&note);
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match offered_by(generator) {
        Ok(most) if can(generator) => (generator, asked().min(most)),
        _ => (generator, 0),
    }
}

#[derive(Clone, Copy)]
enum TargetRate {
    Fixed,
    Display,
    Fps(u32),
}

fn rate(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|n| (20..=9999).contains(n))
}

fn rate_policy() -> (TargetRate, u32) {
    static POLICY: OnceLock<(TargetRate, u32)> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let target = std::env::var("LARP_FG_TARGET").unwrap_or_default();
        let target = if target.trim().eq_ignore_ascii_case("auto") {
            TargetRate::Display
        } else {
            rate(&target).map_or(TargetRate::Fixed, TargetRate::Fps)
        };
        let min = std::env::var("LARP_FG_MIN_FPS").ok().as_deref().and_then(rate).unwrap_or(0);
        (target, min)
    })
}

static DISPLAY_REVISION: AtomicU64 = AtomicU64::new(0);

/// The presenting window moved or the display configuration changed.
pub fn display_changed() {
    DISPLAY_REVISION.fetch_add(1, Relaxed);
}

pub(crate) fn display_revision() -> u64 {
    DISPLAY_REVISION.load(Relaxed)
}

#[derive(Default)]
pub(crate) struct DisplayCap {
    refresh: Option<u32>,
    output: Option<(usize, u64)>,
}

impl DisplayCap {
    #[inline(never)]
    pub(crate) fn limit(&mut self, swap_chain: &IDXGISwapChain3, generated: u32) -> u32 {
        let (target, min) = rate_policy();
        if crate::pacing::active() {
            return crate::pacing::policy_generated(crate::pacing::request(), crate::pacing::refresh(), generated, min);
        }
        if generated == 0 || (min == 0 && !matches!(target, TargetRate::Fps(_))) {
            return generated;
        }
        let key = (swap_chain.as_raw() as usize, DISPLAY_REVISION.load(Relaxed));
        self.refresh_if_changed(key, || display_refresh(swap_chain));
        let cap = self.target();
        let limited = limit_generated(generated, cap, min);
        if limited < generated {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::info!(
                    display_cap_fps = cap, minimum_game_fps = min,
                    requested_multiplier = generated + 1, effective_multiplier = limited + 1,
                    "frame generation: minimum game FPS reduced the multiplier"
                );
            }
        }
        limited
    }

    fn refresh_if_changed(&mut self, key: (usize, u64), query: impl FnOnce() -> Option<u32>) {
        if self.output != Some(key) {
            self.refresh = query();
            self.output = Some(key);
        }
    }

    pub(crate) fn dynamic_target(&self) -> Option<u32> {
        match rate_policy().0 {
            TargetRate::Fixed => None,
            TargetRate::Display => Some(0), // Streamline detects the monitor's refresh itself.
            TargetRate::Fps(_) => Some(self.target()),
        }
    }

    fn target(&self) -> u32 {
        match rate_policy().0 {
            TargetRate::Fixed | TargetRate::Display => self.refresh.unwrap_or(0),
            TargetRate::Fps(hz) => self.refresh.map_or(hz, |refresh| hz.min(refresh)),
        }
    }
}

fn limit_generated(generated: u32, cap: u32, min: u32) -> u32 {
    if cap == 0 || min == 0 {
        return generated;
    }
    generated.min((cap / min).saturating_sub(1))
}

fn display_refresh(swap_chain: &IDXGISwapChain3) -> Option<u32> {
    use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    // SAFETY: live swap chain and a DEVMODEW initialized with its size.
    unsafe {
        let output = swap_chain.GetContainingOutput().ok()?.GetDesc().ok()?;
        let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let read = EnumDisplaySettingsW(output.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode);
        (read != 0 && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
    }
}

#[cfg(test)]
#[test]
fn frame_generation_respects_the_base_rate_floor() {
    assert_eq!(limit_generated(5, 224, 60), 2);
    assert_eq!(limit_generated(3, 120, 60), 1);
    assert_eq!(limit_generated(3, 240, 60), 3);
    assert_eq!(limit_generated(3, 60, 0), 3);
    assert_eq!(limit_generated(1, 116, 60), 0);
    assert_eq!(limit_generated(3, 0, 60), 3);
    assert_eq!(limit_generated(3, 116, 0), 3);
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

fn set_generated_each(each: u32) -> u32 {
    let previous = GENERATED_EACH.swap(each, Relaxed);
    if previous != each {
        crate::hudless::update_wanted();
    }
    previous
}

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: NGX, once [`crate::dlss::prepare`] made it ready, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    crate::hudless::update_wanted();
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let _ = OFFERED[generator.index()].get_or_init(|| match generator {
            Generator::Dlss => available_dlss(),
            Generator::Fsr => available_fsr(),
            Generator::Mvfg => available_mvfg(),
            Generator::Ditto => available_ditto(),
            Generator::Skodar => crate::skodar::offered(),
        });
        let found = offered_by(generator);
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg | Generator::Ditto | Generator::Skodar => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames NGX's feature generates to one of the title's, or why
/// it is not there.
fn available_dlss() -> Result<u32, String> {
    let ngx = crate::dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    // SAFETY: the core's export; it writes the map's pointer.
    let result = unsafe { (ngx.capability)(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let map = Map { params: caps, layout: ngx.layout };
    let available = map.get_i32(c"FrameGeneration.Available");
    let old_driver = map.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (map.get_u32(c"FrameGeneration.MinDriverVersionMajor"), map.get_u32(c"FrameGeneration.MinDriverVersionMinor"));
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax");
    // SAFETY: a map from the capability call, which the caller destroys.
    unsafe { (ngx.destroy)(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err(format!("frame generation needs a newer driver (at least {:?}.{:?})", driver.0, driver.1));
    }
    if available != Some(1) {
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {}; the model nvngx_dlssg.dll is looked for in {})",
            init_result_text(init_result),
            models_place(crate::dlss::model_folder().is_some())
        ));
    }
    if let Some(note) = count_note(most, crate::dlss::model_folder().is_some(), dlssg_version) {
        tracing::info!("{note}");
    }
    crate::mfg::try_unlock_loaded_providers();
    Ok(most.unwrap_or(1).clamp(1, MOST_GENERATED))
}

/// Where NGX looks for the model `nvngx_dlssg.dll`, as a message says it:
/// `folder_named` is whether `LARP_DLSS_PATH` names a model folder
/// (`crate::dlss::model_folder`); without one NGX has the program's own.
fn models_place(folder_named: bool) -> &'static str {
    let named = folder_named;
    if named {
        "the model folder LARP_DLSS_PATH"
    } else {
        "larp.exe's folder, as LARP_DLSS_PATH names no model folder"
    }
}

/// What is said where NGX reports no maximum of generated frames and 1 is
/// taken: `most` is its `DLSSG.MultiFrameCountMax`, none where it has none.
/// Nothing where it reports one. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for a note.
fn count_note(
    most: Option<u32>,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    most.is_none().then(|| {
        format!(
            "frame generation by DLSS: NGX reports no maximum number of generated frames \
             (DLSSG.MultiFrameCountMax), so at most 1 is generated to each frame of the title (2x)\n  3x and 4x may \
             need a newer nvngx_dlssg.dll in {}; {}",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

/// The file version of a program file (a DLL), as its version resource
/// holds it: major, minor, build and revision. Read from the resource's
/// `VS_FIXEDFILEINFO`, found by its signature with the structure version
/// 1.0 behind it (`verrsrc.h`); the signature alone is also in the code of
/// a file that reads version resources itself.
pub(crate) fn file_version(file: &[u8]) -> Option<[u16; 4]> {
    // The signature, then the structure's version where the whole is sought.
    let start = [0xFEEF_04BD_u32.to_le_bytes(), 0x0001_0000_u32.to_le_bytes()].concat();
    let at = file.windows(start.len()).position(|w| w == start)?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let (most, least) = (u32_at(at + 8)?, u32_at(at + 12)?);
    Some([
        (most >> 16) as u16,
        most as u16,
        (least >> 16) as u16,
        least as u16,
    ])
}

/// What a message says of the version of DLSS frame generation's model,
/// `nvngx_dlssg.dll`: `loaded` is the version of the file the process has
/// loaded by that name, `in_folder` that of the file in the model folder.
/// NGX may load a model from elsewhere (one it downloaded, under a name of
/// its own), so only a loaded file's version is said to be the one in use.
fn dlssg_version_said(loaded: Option<[u16; 4]>, in_folder: Option<[u16; 4]>) -> String {
    let dotted = |v: [u16; 4]| format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3]);
    match (loaded, in_folder) {
        (Some(version), _) => format!("the nvngx_dlssg.dll loaded is version {}", dotted(version)),
        (None, Some(version)) => format!(
            "the nvngx_dlssg.dll in the model folder is version {}; NGX may have loaded another",
            dotted(version)
        ),
        (None, None) => {
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known".to_owned()
        }
    }
}

/// [`dlssg_version_said`] of this process and its model folder; the
/// folder's file is read only where none is loaded.
fn dlssg_version() -> String {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const FILE: &str = "nvngx_dlssg.dll";
    let loaded = || {
        let name: Vec<u16> = FILE.encode_utf16().chain(Some(0)).collect();
        // SAFETY: a terminated name.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        // SAFETY: a module's handle and a buffer of the length given.
        let length =
            unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
        // The whole buffer: a path cut short.
        let path = path
            .get(..length)
            .filter(|p| !p.is_empty() && p.len() < 1024)?;
        file_version(&std::fs::read(std::ffi::OsString::from_wide(path)).ok()?)
    };
    let in_folder = || {
        let folder = crate::dlss::model_folder()?;
        file_version(&std::fs::read(std::path::Path::new(&folder).join(FILE)).ok()?)
    };
    let loaded = loaded();
    let in_folder = if loaded.is_none() { in_folder() } else { None };
    dlssg_version_said(loaded, in_folder)
}

#[cfg(test)]
mod dlssg_version_tests {
    use super::{count_note, dlssg_version, dlssg_version_said, file_version, models_place};

    /// A `VS_FIXEDFILEINFO` up to its file version.
    fn fixed(structure: u32, version: [u16; 4]) -> Vec<u8> {
        let [major, minor, build, revision] = version.map(u32::from);
        [
            0xFEEF_04BD,
            structure,
            (major << 16) | minor,
            (build << 16) | revision,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
    }

    #[test]
    fn a_file_version_is_read_from_the_version_resource() {
        let mut file = vec![0x4D, 0x5A, 0x90, 0x00, 0x03];
        file.extend(fixed(0x0001_0000, [310, 2, 1, 0]));
        file.extend([0u8; 16]);
        assert_eq!(file_version(&file), Some([310, 2, 1, 0]));
    }

    /// The driver's `nvngx_dlssg.dll` 310.2.1 has the signature three times
    /// in its code before its resource, each with other bytes behind it.
    #[test]
    fn the_signature_in_code_before_the_resource_is_passed_over() {
        let mut file = fixed(0x00D8_850F, [442, 0, 18432, 0]);
        file.extend([0xCC; 3]);
        file.extend(fixed(0x0001_0000, [310, 9, 16, 0]));
        assert_eq!(file_version(&file), Some([310, 9, 16, 0]));
    }

    #[test]
    fn a_file_without_a_version_resource_has_no_version() {
        assert_eq!(file_version(b"MZ, and nothing of a version"), None);
        assert_eq!(file_version(&fixed(0x00D8_850F, [442, 0, 18432, 0])), None);
        // The resource cut short of its version.
        assert_eq!(
            file_version(&fixed(0x0001_0000, [310, 2, 1, 0])[..12]),
            None
        );
        assert_eq!(file_version(&[]), None);
    }

    #[test]
    fn the_loaded_file_is_the_one_whose_version_is_said_to_be_in_use() {
        let said = dlssg_version_said(Some([310, 2, 1, 0]), Some([310, 9, 16, 0]));
        assert_eq!(said, "the nvngx_dlssg.dll loaded is version 310.2.1.0");
    }

    #[test]
    fn the_folders_file_is_not_said_to_be_the_one_in_use() {
        let said = dlssg_version_said(None, Some([310, 9, 16, 0]));
        assert_eq!(
            said,
            "the nvngx_dlssg.dll in the model folder is version 310.9.16.0; NGX may have loaded another"
        );
    }

    #[test]
    fn no_file_found_is_said_so() {
        let said = dlssg_version_said(None, None);
        assert_eq!(
            said,
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known"
        );
    }

    /// Whatever this process and its environment have, one of the three is said.
    #[test]
    fn something_is_said_of_this_process() {
        let said = dlssg_version();
        assert!(said.contains("nvngx_dlssg.dll"), "{said}");
    }

    #[test]
    fn a_missing_most_count_is_noted_with_the_models_version() {
        let note = count_note(None, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("a note");
        assert!(
            note.contains("at most 1 is generated to each frame of the title (2x)"),
            "{note}"
        );
        assert!(note.starts_with("frame generation by DLSS: "), "{note}");
        assert!(note.contains("DLSSG.MultiFrameCountMax"), "{note}");
        assert!(
            note.contains("3x and 4x may need a newer nvngx_dlssg.dll"),
            "{note}"
        );
        assert!(
            note.ends_with(
                "in the model folder LARP_DLSS_PATH; the nvngx_dlssg.dll loaded is version 310.2.1.0"
            ),
            "{note}"
        );
    }

    #[test]
    fn without_a_model_folder_the_note_names_the_programs_own() {
        let note =
            count_note(None, false, || "its version is not known".to_owned()).expect("a note");
        assert!(
            note.ends_with(
                "nvngx_dlssg.dll in larp.exe's folder, as LARP_DLSS_PATH names no model folder; its version is not known"
            ),
            "{note}"
        );
        assert!(!note.contains("the model folder LARP_DLSS_PATH"), "{note}");
    }

    #[test]
    fn the_models_place_is_the_folder_named_or_the_programs_own() {
        assert_eq!(models_place(true), "the model folder LARP_DLSS_PATH");
        assert_eq!(
            models_place(false),
            "larp.exe's folder, as LARP_DLSS_PATH names no model folder"
        );
    }

    #[test]
    fn a_most_count_ngx_reports_is_not_noted_and_no_file_is_read() {
        for most in [1, 3] {
            assert_eq!(
                count_note(Some(most), true, || panic!("the version was asked for")),
                None
            );
            assert_eq!(
                count_note(Some(most), false, || panic!("the version was asked for")),
                None
            );
        }
    }
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
/// The layer's own generator needs only the frame's inputs, which come with the title's upscaler dispatch.
fn available_mvfg() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(crate::mvfg::MOST)
}

fn available_fsr() -> Result<u32, String> {
    let amd = crate::ffx::Library::Amd;
    crate::ffx::prepare(amd).map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> =
        crate::ffx::versions(amd, crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// The most frames DittoSR generates to one of the title's, or why it is
/// not there: its runtime. It lists no frame generation versions; whether
/// it makes a context (its ini's `frame_gen=1`) is found when one is made.
fn available_ditto() -> Result<u32, String> {
    crate::ffx::prepare(crate::ffx::Library::Ditto).map_err(|why| format!("DittoSR is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    late_input: Option<framewarp::Input>,
}

static COPIES: Mutex<VecDeque<Arc<InputCopies>>> = Mutex::new(VecDeque::new());
const MAX_COPIES: usize = 4;

/// Streamline may still be reading tags from earlier presents when the next
/// dispatch writes inputs. Hold distinct pairs until both the recording and
/// the pending Streamline presents have released them.
static SKODAR_COPIES: Mutex<VecDeque<Arc<InputCopies>>> = Mutex::new(VecDeque::new());
const MAX_SKODAR_COPIES: usize = 16;

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; `None` records an explicit missed upscale on that list.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The last submitted dispatch, until present. `Some(None)` is an explicit
/// miss: a recovery before that same present cannot reuse pre-miss history.
static SUBMITTED: Mutex<Option<Option<Inputs>>> = Mutex::new(None);

fn take_submitted() -> Option<Inputs> {
    held(&SUBMITTED).take().flatten()
}

/// `None` means a missed dispatch or no earlier dispatch. A failed copy or
/// missed upscale, like an explicit cut, breaks continuity even if a later
/// dispatch supplies usable resources.
fn carry_reset<T>(
    previous: Option<&mut Option<T>>,
    next: &mut Option<T>,
    reset: impl Fn(&mut T) -> &mut bool,
) {
    if let (Some(prior), Some(input)) = (previous, next) {
        *reset(input) |= prior.as_mut().is_none_or(|earlier| *reset(earlier));
    }
}

fn wants_inputs() -> bool {
    generated_each() != 0
        || ((crate::slfg::live() || (skodar_asked() && crate::skodar::ready())) && asked() != 0)
        || crate::xefg::presents()
        || framewarp::wanted()
}

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t);
            crate::residency::set_resource(&host.device, t, crate::residency::Priority::Critical);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the
/// ones there are if they fit, else new ones.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let for_skodar = skodar_asked() && crate::skodar::ready();
    let (pool, limit) = if for_skodar { (&SKODAR_COPIES, MAX_SKODAR_COPIES) } else { (&COPIES, MAX_COPIES) };
    let mut set = held(pool);
    let keys = [depth_key, vectors_key];
    set.retain(|c| c.made_for == keys || Arc::strong_count(c) > 1);
    if let Some(index) = set.iter().position(|c| c.made_for == keys && Arc::strong_count(c) == 1) {
        let copies = set.remove(index)?;
        set.push_back(copies.clone());
        return Some(copies);
    }
    if set.len() >= limit {
        return None;
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made = Arc::new(InputCopies {
        depth: texture(&like(depth_desc), INPUT_REST)?,
        vectors: texture(&like(vectors_desc), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    set.push_back(made.clone());
    Some(made)
}

/// What the card's time in [`dispatched`]'s copies goes under
/// (`crate::cardzones`).
pub(crate) const CARD_INPUTS: &str = "layer: frame generation's copies of depth and motion vectors";

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    // Streamline (`crate::slfg`) and Intel XeSS FG (`crate::xefg`) tag the same copies.
    if !wants_inputs() {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        pending_input(title_list, None);
        return;
    };
    let Some(copies) = input_copies(depth, vectors) else {
        pending_input(title_list, None);
        return;
    };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    crate::cardzones::own(list, CARD_INPUTS);
    list.mark_work();
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
        late_input: framewarp::sample(),
    };
    pending_input(title_list, Some(inputs));
}

/// Replaces inputs from an earlier dispatch on `title_list` with a miss marker,
/// clearing the submitted slot only if the list actually reaches submission.
pub(crate) fn missed_upscale(title_list: Option<This>) {
    if let Some(title_list) = title_list && wants_inputs() {
        pending_input(title_list, None);
    }
}

fn pending_input(title_list: This, mut inputs: Option<Inputs>) {
    let key = title_list as usize;
    if key == 0 {
        return;
    }
    let mut pending = held(&PENDING);
    let prior = pending.iter_mut().find(|(k, _)| *k == key).map(|(_, item)| item);
    carry_reset(prior, &mut inputs, |i| &mut i.reset);
    record_pending(&mut pending, key, inputs);
    PENDING_ANY.store(true, Relaxed);
}

fn record_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize, inputs: Option<T>) {
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
}

fn take_pending<T>(pending: &mut Vec<(usize, T)>, list: usize) -> Option<T> {
    let index = pending.iter().position(|(key, _)| *key == list)?;
    Some(pending.remove(index).1)
}

/// The title discards this recording on list reset or destruction. Inputs
/// already moved to SUBMITTED still belong to the upcoming present.
pub(crate) fn discard_recording(list: This) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    let _ = take_pending(&mut pending, list as usize);
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(mut inputs) = take_pending(&mut pending, list as usize) {
            let mut submitted = held(&SUBMITTED);
            // A dispatch (or miss) no present took: its reset still counts.
            carry_reset(submitted.as_mut(), &mut inputs, |i| &mut i.reset);
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = take_submitted()?;
    let camera = i
        .camera
        .as_ref()
        .and_then(|c| View::of(c, &i))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

#[cfg(test)]
#[test]
fn a_discarded_recording_has_no_inputs_when_its_list_is_reused() {
    let mut pending = vec![(1, "discarded recording"), (2, "another list")];
    assert_eq!(take_pending(&mut pending, 1), Some("discarded recording"));
    assert_eq!(take_pending(&mut pending, 1), None);
    assert_eq!(take_pending(&mut pending, 2), Some("another list"));
}

#[cfg(test)]
#[test]
fn missed_upscale_carries_reset_into_subsequent_recovery() {
    let mut prior: Option<Option<bool>> = Some(None);
    let mut next: Option<bool> = Some(false);
    carry_reset(prior.as_mut(), &mut next, |r| r);
    assert_eq!(next, Some(true));

    // A non-reset prior does not force a reset.
    let mut prior_ok: Option<Option<bool>> = Some(Some(false));
    let mut next_ok: Option<bool> = Some(false);
    carry_reset(prior_ok.as_mut(), &mut next_ok, |r| r);
    assert_eq!(next_ok, Some(false));
}

pub(crate) type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

pub(crate) fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// Upper bound on far-plane distance passed to DLSS-G when a title uses an
/// infinite or very large far plane (`f32::INFINITY` / `f32::MAX`).
const FAR_LIMIT: f64 = 1e30;

/// Left-handed row-vector perspective (`+X` right, `+Y` up, `+Z` forward),
/// matching NVIDIA NGX DLSS-G and Streamline (`sl::Constants`) conventions.
/// Depth maps to `[0, 1]` (or `[1, 0]` when `depth_inverted` is true).
pub(crate) fn perspective_lh(near: f64, far: f64, fov: f64, aspect: f64, depth_inverted: bool) -> Option<(M4, M4, f32)> {
    if !(near.is_finite()
        && !far.is_nan()
        && near > 0.0
        && near < far.min(FAR_LIMIT)
        && fov.is_finite()
        && fov > 0.01
        && fov < 3.1
        && aspect.is_finite()
        && aspect > 0.1
        && aspect < 10.0)
    {
        return None;
    }
    let sy = 1.0 / (fov * 0.5).tan();
    let sx = sy / aspect;
    let (a, b) = match (far >= FAR_LIMIT, depth_inverted) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (false, true) => (-near / (far - near), near * far / (far - near)),
        (true, false) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    let to_clip = [
        [sx, 0.0, 0.0, 0.0],
        [0.0, sy, 0.0, 0.0],
        [0.0, 0.0, a, 1.0],
        [0.0, 0.0, b, 0.0],
    ];
    let from_clip = [
        [1.0 / sx, 0.0, 0.0, 0.0],
        [0.0, 1.0 / sy, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0 / b],
        [0.0, 0.0, 1.0, -a / b],
    ];
    if !to_clip.iter().chain(&from_clip).flatten().all(|v| v.is_finite()) {
        return None;
    }
    Some((to_clip, from_clip, far.min(FAR_LIMIT) as f32))
}

/// A camera as the feature wants it: left-handed view space (`+X` right, `+Y`
/// up, `+Z` forward), row vectors standing to the left of each matrix
/// (translation in the fourth row).
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space (`+Z` forward) to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space (`+Z` forward) to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names. Converts the title's right-handed camera basis (`-Z` forward)
    /// into DLSS-G's left-handed view space (`+Z` forward) so `to_clip`,
    /// `from_clip`, `clip_to_prev_clip`, and `axes()` all agree.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        Self::of_parts(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    fn of_parts(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        if camera.near.is_nan() || camera.far.is_nan() || planes.iter().any(|p| p.is_nan()) {
            return None;
        }
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| {
            (a >= FAR_LIMIT && b >= FAR_LIMIT) || (a - b).abs() <= 1e-3 * a.abs().max(b.abs())
        };
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let (to_clip, from_clip, far_clamped) = perspective_lh(near, far, fov, aspect, depth_inverted)?;
        // Convert the title's `-Z` forward basis into DLSS-G's `+Z` forward LH view space.
        let forward = [-back[0], -back[1], -back[2]];
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [forward[0], forward[1], forward[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of an orthonormal basis and translation.
        let from_world = [
            [right[0], up[0], forward[0], 0.0],
            [right[1], up[1], forward[1], 0.0],
            [right[2], up[2], forward[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, forward), 1.0],
        ];
        Some(View {
            to_world,
            from_world,
            to_clip,
            from_clip,
            near: near as f32,
            far: far_clamped,
            fov: fov as f32,
            aspect: aspect as f32,
        })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    pub(crate) fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize| [0, 1, 2].map(|j| self.to_world[i][j] as f32);
        [row(0), row(1), row(2), row(3)]
    }
}

/// World-to-view and unjittered view-to-clip matrices (row-major, row vectors) for DLSS Ray
/// Reconstruction (`crate::dlss`), or `None` if no matching camera record is available.
pub(crate) fn camera_matrices(planes: [f32; 2], fov: f32, depth_inverted: bool) -> Option<[[[f32; 4]; 4]; 2]> {
    let camera = CAMERA_SOURCE.get().and_then(|read| read())?;
    let view = View::of_parts(&camera, planes, fov, depth_inverted)?;
    Some([single(&view.from_world), single(&view.to_clip)])
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What a generator's feature is made for: one is made again when any of
/// it changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]); 0 for DLSS.
    flags: u32,
}

/// A generator's feature: NGX's, or AMD's context.
struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

/// NGX's feature and the map it is evaluated with.
struct NgxFeature {
    handle: usize,
    params: usize,
}

impl Drop for NgxFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: a handle and a map from the core; every list of ours that
        // evaluated the feature has run ([`Presenting::retire`], or waited
        // for when frame generation goes off: [`switch`]).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// A late pacer cannot display pictures at deadlines already passed.
/// Keep the newest one due, but never skip the title's own picture.
fn take_due(waiting: &mut VecDeque<(Instant, Shown)>, now: Instant) -> Option<(Shown, u64)> {
    let mut skipped = 0;
    while let Some(&(at, shown)) = waiting.front() {
        if at > now { break; }
        waiting.pop_front();
        if shown == Shown::Kept || waiting.front().is_none_or(|&(next, _)| next > now) {
            return Some((shown, skipped));
        }
        skipped += 1;
    }
    None
}

#[cfg(test)]
#[test]
fn late_pacer_skips_only_superseded_generated_pictures() {
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    let batch = || VecDeque::from([(at(8), Shown::Generated(1)), (at(16), Shown::Generated(2)), (at(24), Shown::Kept)]);
    let mut q = batch();
    assert!(take_due(&mut q, at(7)).is_none());
    for (ms, want) in [(8, Shown::Generated(1)), (16, Shown::Generated(2)), (24, Shown::Kept)] {
        assert!(take_due(&mut q, at(ms)) == Some((want, 0)));
    }
    let mut q = batch();
    assert!(take_due(&mut q, at(17)) == Some((Shown::Generated(2), 1)));
    assert!(take_due(&mut q, at(24)) == Some((Shown::Kept, 0)));
    let mut q = batch();
    assert!(take_due(&mut q, at(40)) == Some((Shown::Kept, 2)));
    assert!(q.is_empty());
}

struct WarpBatch {
    motion: framewarp::Motion,
    copies: Arc<InputCopies>,
    depth_inverted: bool,
    generated: u32,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
/// Outcome of submitting one of [`Presenting`]'s command lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunOutcome {
    /// Submitted and fence signalled cleanly.
    Submitted,
    /// Not submitted (recording returned false, or pre-execute failure).
    NotSubmitted,
    /// `ExecuteCommandLists` ran, but `Signal()` failed; the allocator/list is
    /// quarantined and callers MUST retain all referenced resource leases until
    /// the executing queue is proven drained.
    SignalFailed,
}

impl RunOutcome {
    fn submitted(self) -> bool {
        self == Self::Submitted
    }
}

/// One slot in [`Presenting`]'s double-buffered picture ring: the picture set
/// plus the last `PresentQueue` fence value that read from it (`0` if never).
struct PictureSlot {
    pictures: Arc<Pictures>,
    read_fence: u64,
}

/// Returns the fence value `GRAPHICS` must wait on before overwriting a picture
/// slot, or `0` when the slot's last `PresentQueue` read has already completed.
#[inline]
const fn slot_wait_fence(read_fence: u64, completed: u64) -> u64 {
    if read_fence > completed { read_fence } else { 0 }
}

struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// Swap-chain-bound dedicated `PresentQueue` (`None` when swap chain is owned by `GRAPHICS`).
    present_queue: Option<Arc<crate::present_queue::PresentQueue>>,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours (shared monotonically
    /// across `GRAPHICS` eval/prepare and `PresentQueue` show/warp lists).
    sent: u64,
    /// Queue-local completion fence used strictly on `GRAPHICS` for quarantine
    /// recovery so `wait()` NEVER signals or rewinds the shared `fence`.
    graphics_drain_fence: ID3D12Fence,
    graphics_drain_sent: u64,
    /// Value of `fence` signalled behind the latest FG evaluation / warp prepare on `GRAPHICS`.
    eval_sent: u64,
    /// Set if `ExecuteCommandLists` ran on `GRAPHICS` and `Signal()` failed.
    quarantined_graphics: bool,
    /// Set if `ExecuteCommandLists` ran on `PresentQueue` and `Signal()` failed.
    quarantined_present_queue: bool,
    lists: Vec<OwnList>,
    /// Submitted lists whose post-execute `Signal()` failed; held alive and
    /// never reused until a proven queue-local drain completes.
    quarantined_lists: Vec<OwnList>,
    /// Resources (Warp input leases, title textures, panels, old Warp contexts)
    /// held alive until the executing queue is proven drained.
    quarantined_objects: Vec<Box<dyn std::any::Any + Send>>,
    /// Ping-pong ring of 2 picture sets so `GRAPHICS` can record/evaluate frame N
    /// while `PresentQueue` is still presenting frame N-1 without cross-queue stalls.
    pictures: [Option<PictureSlot>; 2],
    /// Slot currently presented by `show()` / `pacer()` / `catch_up()`.
    active_slot: usize,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times.
    waiting: VecDeque<(Instant, Shown)>,
    /// End of the last real Present and the fence for its back-buffer copy.
    /// A late real picture still needs a slot before the next generated one.
    last_kept: Option<(Instant, u64)>,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    warp: Option<framewarp::Context>,
    warp_batch: Option<WarpBatch>,
    warp_earlier: Option<framewarp::Stamp>,
    warp_omega: [f64; 2],
    was_bare: bool,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// The first generated picture of the title's last frame, until the card
    /// has made it: our fence's value behind it, and the title's present.
    /// The pictures that wait are shown at their steps from when it is made
    /// ([`pacer`]), not from the present: it is shown the moment it is made,
    /// a generation's time after the present, and the title's own picture,
    /// ready long before its time, would otherwise follow it by that much
    /// less than a step (short and long steps in turn).
    anchor: Option<(u64, Instant)>,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);
/// Set when a native FG toggle-off drain timed out and kept `PRESENTING` alive
/// so subsequent presents retry retirement without waiting for a resize.
static PENDING_RETIRE: AtomicBool = AtomicBool::new(false);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();
static PACER_WAKE: OnceLock<usize> = OnceLock::new();

const DEFAULT_FG_SPIN_US: u64 = 750;
const MAX_FG_SPIN_US: u64 = 3000;

fn parse_fg_spin_us(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(DEFAULT_FG_SPIN_US, |us| us.min(MAX_FG_SPIN_US))
}

fn fg_spin_margin() -> Duration {
    static MARGIN: OnceLock<Duration> = OnceLock::new();
    *MARGIN.get_or_init(|| {
        let raw = std::env::var("LARP_FG_SPIN_US").ok();
        let us = parse_fg_spin_us(raw.as_deref());
        if raw.is_some() {
            tracing::info!(spin_us = us, "frame generation pacer: spin tail configured (LARP_FG_SPIN_US)");
        }
        Duration::from_micros(us)
    })
}

/// Computes `(sleep_duration, should_spin_tail)` for [`PacerTimer::wait`].
/// When `allow_spin` is `false`, never subtracts `spin_margin` and never spins,
/// preventing `THREAD_PRIORITY_HIGHEST` busy-loops on short sleeps.
#[inline]
fn pacer_wait_plan(duration: Duration, spin_margin: Duration, allow_spin: bool) -> (Duration, bool) {
    if !allow_spin {
        return (duration, false);
    }
    (duration.saturating_sub(spin_margin), true)
}

/// Converts a positive sleep duration into negative 100 ns relative ticks for
/// Win32 `SetWaitableTimer`, saturating safely without lossy casts.
#[inline]
fn waitable_timer_ticks(sleep: Duration) -> i64 {
    let ticks = i64::try_from(sleep.as_nanos() / 100).unwrap_or(i64::MAX).max(1);
    -ticks
}

struct PacerTimer {
    timer: windows_sys::Win32::Foundation::HANDLE,
    /// Auto-reset Win32 event armed with `ID3D12Fence::SetEventOnCompletion` for
    /// zero-CPU GPU anchor waits.
    fence_event: windows_sys::Win32::Foundation::HANDLE,
}

impl PacerTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: unnamed, auto-reset high-resolution timer and fence event.
        unsafe {
            let timer = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            if timer.is_null() {
                return None;
            }
            let fence_event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            if fence_event.is_null() {
                let _ = CloseHandle(timer);
                return None;
            }
            Some(Self { timer, fence_event })
        }
    }

    fn wait(&self, deadline: Instant, wake: usize, allow_spin: bool) {
        use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{INFINITE, SetWaitableTimer, WaitForMultipleObjects};
        let duration = deadline.saturating_duration_since(Instant::now());
        let (sleep, spin_tail) = pacer_wait_plan(duration, fg_spin_margin(), allow_spin);
        if !sleep.is_zero() {
            let ticks = waitable_timer_ticks(sleep);
            // SAFETY: the relative due time and both handles remain valid for the wait.
            unsafe {
                if SetWaitableTimer(self.timer, &ticks, 0, None, std::ptr::null(), 0) == 0 {
                    std::thread::sleep(sleep);
                } else if WaitForMultipleObjects(2, [self.timer, wake as HANDLE].as_ptr(), 0, INFINITE) != WAIT_OBJECT_0
                {
                    return;
                }
            }
        }
        if spin_tail {
            // Instant is backed by QPC on Windows.
            while Instant::now() < deadline {
                std::hint::spin_loop();
            }
        }
    }

    /// Blocks with zero CPU usage until `fence` reaches `target`, `deadline`
    /// elapses, or `wake` is signalled by a new title present.
    fn wait_fence(&self, fence: &ID3D12Fence, target: u64, deadline: Instant, wake: usize) {
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Threading::{INFINITE, ResetEvent, SetWaitableTimer, WaitForMultipleObjects};
        // SAFETY: live D3D12 fence.
        let completed = unsafe { fence.GetCompletedValue() };
        if completed == u64::MAX || completed >= target {
            return;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        let ticks = waitable_timer_ticks(rem);
        // SAFETY: clear any stale completion from an earlier timed-out anchor wait
        // before arming `SetEventOnCompletion` (which immediately signals if `target`
        // already passed), then sleep until fence completion, timeout, or `wake`.
        unsafe {
            let _ = ResetEvent(self.fence_event);
            let armed = fence.SetEventOnCompletion(target, windows::Win32::Foundation::HANDLE(self.fence_event)).is_ok();
            if armed && SetWaitableTimer(self.timer, &ticks, 0, None, std::ptr::null(), 0) != 0 {
                let handles = [self.fence_event, self.timer, wake as HANDLE];
                let _ = WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE);
                return;
            }
        }
        // Fallback if SetEventOnCompletion or SetWaitableTimer fails: bounded sleep without spin.
        self.wait(Instant::now() + rem.min(Duration::from_micros(500)), wake, false);
    }
}

impl Drop for PacerTimer {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of both handles.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.fence_event);
            windows_sys::Win32::Foundation::CloseHandle(self.timer);
        }
    }
}

// A generated picture requires HUD compositing whenever a warp batch was
// prepared. If its descriptor slot is busy, keep the next real flip in order.
fn skip_paced_picture(shown: Shown, warp_batch: bool, has_output: bool) -> bool {
    matches!(shown, Shown::Generated(_)) && warp_batch && !has_output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackStep {
    Copy,
    Stretch,
    Layers,
    Panel,
    Ingame,
}

#[derive(Clone, Copy, Debug)]
struct BackWork {
    copy: bool,
    stretch: bool,
    layered: bool,
    panel: bool,
}

fn back_plan(work: BackWork) -> impl Iterator<Item = (BackStep, D3D12_RESOURCE_STATES)> {
    let mut state = D3D12_RESOURCE_STATE_PRESENT;
    [
        (work.copy, BackStep::Copy, Some(D3D12_RESOURCE_STATE_COPY_DEST)),
        (work.stretch, BackStep::Stretch, Some(D3D12_RESOURCE_STATE_RENDER_TARGET)),
        (work.layered, BackStep::Layers, Some(D3D12_RESOURCE_STATE_RENDER_TARGET)),
        (work.panel, BackStep::Panel, Some(D3D12_RESOURCE_STATE_COPY_DEST)),
        (true, BackStep::Ingame, None),
    ]
    .into_iter()
    .filter(|(wanted, ..)| *wanted)
    .map(move |(_, step, needs)| {
        state = needs.unwrap_or(state);
        (step, state)
    })
}

#[cfg(test)]
mod back_plan_tests {
    use super::{BackStep, BackWork, back_plan};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATES,
    };

    fn work(copy: bool, stretch: bool, layered: bool, panel: bool) -> BackWork {
        BackWork { copy, stretch, layered, panel }
    }

    fn ingame_state(w: BackWork) -> D3D12_RESOURCE_STATES {
        let plan: Vec<_> = back_plan(w).collect();
        assert_eq!(plan.last().map(|s| s.0), Some(BackStep::Ingame), "{w:?}");
        assert_eq!(plan.iter().filter(|s| s.0 == BackStep::Ingame).count(), 1, "{w:?}");
        plan.last().expect("ingame step").1
    }

    #[test]
    fn the_overlay_is_told_the_state_each_fg_path_leaves_the_buffer_in() {
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let present = D3D12_RESOURCE_STATE_PRESENT;
        assert_eq!(ingame_state(work(true, false, false, false)), copy_dest, "a whole-picture copy");
        assert_eq!(ingame_state(work(false, true, false, false)), target, "a stretched picture");
        assert_eq!(ingame_state(work(false, false, false, false)), present, "a direct warp");
        assert_eq!(ingame_state(work(false, false, true, false)), target, "a direct warp under planes");
        assert_eq!(ingame_state(work(true, false, true, false)), target, "a copy under planes");
        assert_eq!(ingame_state(work(false, true, true, false)), target, "a stretch under planes");
        for (copy, stretch, layered) in [(true, false, false), (false, true, false), (false, false, false), (false, false, true)] {
            assert_eq!(ingame_state(work(copy, stretch, layered, true)), copy_dest, "the legacy panel last");
        }
    }

    #[test]
    fn every_step_runs_in_the_state_it_needs_and_in_order() {
        for bits in 0..16u8 {
            let w = work(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            let plan: Vec<_> = back_plan(w).collect();
            let wanted = [w.copy, w.stretch, w.layered, w.panel, true];
            let steps = [BackStep::Copy, BackStep::Stretch, BackStep::Layers, BackStep::Panel, BackStep::Ingame];
            let expected: Vec<_> = steps.iter().zip(wanted).filter(|(_, on)| *on).map(|(s, _)| *s).collect();
            assert_eq!(plan.iter().map(|s| s.0).collect::<Vec<_>>(), expected, "{w:?}");
            for (step, at) in &plan {
                match step {
                    BackStep::Copy | BackStep::Panel => assert_eq!(*at, D3D12_RESOURCE_STATE_COPY_DEST, "{w:?}"),
                    BackStep::Stretch | BackStep::Layers => assert_eq!(*at, D3D12_RESOURCE_STATE_RENDER_TARGET, "{w:?}"),
                    BackStep::Ingame => {}
                }
            }
            let before = plan.iter().rev().nth(1).map_or(D3D12_RESOURCE_STATE_PRESENT, |s| s.1);
            assert_eq!(ingame_state(w), before, "{w:?}");
        }
    }
}

#[cfg(test)]
#[test]
fn missing_warp_slot_drops_only_the_generated_picture() {
    assert!(skip_paced_picture(Shown::Generated(0), true, false));
    assert!(!skip_paced_picture(Shown::Kept, true, false));
    assert!(!skip_paced_picture(Shown::Generated(0), false, false));
    assert!(!skip_paced_picture(Shown::Generated(0), true, true));
}

#[cfg(test)]
#[test]
fn output_refresh_is_reused_until_the_display_or_swap_chain_changes() {
    let mut cap = DisplayCap::default();
    cap.refresh_if_changed((1, 0), || Some(120));
    cap.refresh_if_changed((1, 0), || panic!("same output revision"));
    assert_eq!(cap.refresh, Some(120));
    cap.refresh_if_changed((1, 1), || Some(144));
    assert_eq!(cap.refresh, Some(144));
    cap.refresh_if_changed((2, 1), || None);
    assert_eq!(cap.refresh, None);
}

fn wake_pacer() {
    WAITING.notify_one();
    if let Some(&wake) = PACER_WAKE.get().filter(|&&wake| wake != 0) {
        // SAFETY: a process-lifetime auto-reset event.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(wake as _) };
    }
}


impl Presenting {
    fn new(
        host: &Host,
        swap_chain: &IDXGISwapChain3,
        present_queue: Option<Arc<crate::present_queue::PresentQueue>>,
        window: ([u32; 2], DXGI_FORMAT),
    ) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        let graphics_drain_fence =
            unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            present_queue,
            window,
            fence,
            sent: 0,
            graphics_drain_fence,
            graphics_drain_sent: 0,
            eval_sent: 0,
            quarantined_graphics: false,
            quarantined_present_queue: false,
            lists: Vec::new(),
            quarantined_lists: Vec::new(),
            quarantined_objects: Vec::new(),
            pictures: [None, None],
            active_slot: 0,
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last_kept: None,
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            warp: None,
            warp_batch: None,
            warp_earlier: None,
            warp_omega: [0.0; 2],
            was_bare: false,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            anchor: None,
        })
    }

    fn is_quarantined(&self) -> bool {
        self.quarantined_graphics || self.quarantined_present_queue
    }

    #[inline]
    fn active_read_fence(&self) -> u64 {
        self.pictures[self.active_slot].as_ref().map_or(0, |s| s.read_fence)
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool) -> RunOutcome {
        self.run_with_wait(host, 0, record)
    }

    /// Like [`run`], additionally ordering `GRAPHICS` after `wait_read` on
    /// `self.fence` only when `PresentQueue` is active and `wait_read` has not
    /// yet completed on the GPU.
    #[inline(never)]
    fn run_with_wait(
        &mut self,
        host: &Host,
        wait_read: u64,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool,
    ) -> RunOutcome {
        if self.is_quarantined() {
            return RunOutcome::NotSubmitted;
        }
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        if finished == u64::MAX {
            return RunOutcome::NotSubmitted;
        }
        self.retiring.retain(|(value, _)| *value > finished);
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        crate::pacing::unpaced!(warn, error = %e, "frame generation: no host list");
                        return RunOutcome::NotSubmitted;
                    }
                }
            }
        };
        let wait_read = slot_wait_fence(wait_read, finished);
        let has_pq = self.present_queue.is_some();
        let next = self.sent + 1;
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs.
        let prepared = unsafe {
            let own = &mut self.lists[index];
            (|| -> windows::core::Result<bool> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                let submit = record(&own.list);
                own.list.Close()?;
                if submit && has_pq && wait_read != 0 {
                    host.with_queue(crate::queues::GRAPHICS, |g| g.Wait(&self.fence, wait_read))?;
                }
                Ok(submit)
            })()
        };
        match prepared {
            Ok(false) => RunOutcome::NotSubmitted,
            Err(e) => {
                crate::pacing::unpaced!(warn, error = %e, "frame generation: a list of ours did not run");
                RunOutcome::NotSubmitted
            }
            Ok(true) => {
                let run_outcome = host.with_graphics_queue(|| host.run_own(&self.lists[index].list, &self.fence, next));
                match run_outcome {
                    crate::host::OwnRun::Submitted => {
                        self.sent = next;
                        self.lists[index].sent = next;
                        RunOutcome::Submitted
                    }
                    crate::host::OwnRun::NotSubmitted(e) => {
                        crate::pacing::unpaced!(warn, error = %e, "frame generation: a list of ours did not submit");
                        RunOutcome::NotSubmitted
                    }
                    crate::host::OwnRun::SignalFailed(e) => {
                        crate::pacing::unpaced!(
                            warn,
                            error = %e,
                            "frame generation: GRAPHICS fence signal failed after execute; quarantining list and leases until drain"
                        );
                        let bad = self.lists.swap_remove(index);
                        self.quarantined_lists.push(bad);
                        self.quarantined_graphics = true;
                        RunOutcome::SignalFailed
                    }
                }
            }
        }
    }

    /// Runs `record` on the swap chain's bound dedicated `PresentQueue`,
    /// waiting ONLY on the FG evaluation fence (`self.eval_sent`) so paced
    /// presents and Frame Warp UAV compute never queue behind the title's next
    /// frame draws on `GRAPHICS`.
    fn run_on_present_queue(
        &mut self,
        host: &Host,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool,
    ) -> RunOutcome {
        if self.is_quarantined() {
            return RunOutcome::NotSubmitted;
        }
        let Some(pq) = self.present_queue.clone() else {
            return RunOutcome::NotSubmitted;
        };
        if pq.is_quarantined() {
            return RunOutcome::NotSubmitted;
        }
        // SAFETY: our shared monotonic fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        if finished == u64::MAX {
            return RunOutcome::NotSubmitted;
        }
        self.retiring.retain(|(value, _)| *value > finished);
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain allocator/list creation on DIRECT queue type.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator =
                            host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(
                            0,
                            D3D12_COMMAND_LIST_TYPE_DIRECT,
                            &allocator,
                            None,
                        )?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        crate::pacing::unpaced!(warn, error = %e, "frame generation: no PresentQueue list");
                        return RunOutcome::NotSubmitted;
                    }
                }
            }
        };
        let queue = pq.queue();
        let wait_eval = self.eval_sent;
        let next = self.sent + 1;
        // SAFETY: `own` is idle (`own.sent <= finished`), `eval_sent` was already
        // signalled on `GRAPHICS`, and `list.cast()` runs BEFORE `ExecuteCommandLists`
        // so any pre-execute error leaves the list cleanly unsubmitted.
        let prepared = unsafe {
            let own = &mut self.lists[index];
            (|| -> windows::core::Result<Option<ID3D12CommandList>> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                let submit = record(&own.list);
                own.list.Close()?;
                if !submit {
                    return Ok(None);
                }
                let cmd: ID3D12CommandList = own.list.cast()?;
                if wait_eval != 0 {
                    queue.Wait(&self.fence, wait_eval)?;
                }
                Ok(Some(cmd))
            })()
        };
        match prepared {
            Ok(None) => RunOutcome::NotSubmitted,
            Err(e) => {
                crate::pacing::unpaced!(warn, error = %e, "frame generation: PresentQueue list did not submit");
                RunOutcome::NotSubmitted
            }
            Ok(Some(cmd)) => {
                // SAFETY: closed, validated command list submitted on the owning queue.
                let sig = unsafe {
                    queue.ExecuteCommandLists(&[Some(cmd)]);
                    queue.Signal(&self.fence, next)
                };
                match sig {
                    Ok(()) => {
                        self.sent = next;
                        self.lists[index].sent = next;
                        if let Some(slot) = self.pictures[self.active_slot].as_mut() {
                            slot.read_fence = next;
                        }
                        RunOutcome::Submitted
                    }
                    Err(e) => {
                        crate::pacing::unpaced!(
                            warn,
                            error = %e,
                            "frame generation: PresentQueue fence signal failed after execute; quarantining list and leases until drain"
                        );
                        let bad = self.lists.swap_remove(index);
                        self.quarantined_lists.push(bad);
                        self.quarantined_present_queue = true;
                        RunOutcome::SignalFailed
                    }
                }
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Retires `thing` normally on [`RunOutcome::Submitted`], or holds it in
    /// `quarantined_objects` on [`RunOutcome::SignalFailed`] so live GPU inputs
    /// cannot be recycled while an untracked list still reads them.
    fn hold_for_run(&mut self, outcome: RunOutcome, thing: Box<dyn std::any::Any + Send>) {
        match outcome {
            RunOutcome::Submitted => self.retire(thing),
            RunOutcome::SignalFailed => self.quarantined_objects.push(thing),
            RunOutcome::NotSubmitted => {}
        }
    }

    /// Shows one of our pictures: put into the swap chain's buffer on
    /// `PresentQueue` (or `GRAPHICS` if `PresentQueue` is off / in fallback),
    /// with Frame Warp UAV compute and planes over it, then presented.
    fn show(&mut self, host: &Host, shown: Shown) {
        if self.is_quarantined() {
            return;
        }
        let Some(pictures) = self.pictures[self.active_slot].as_ref().map(|s| s.pictures.clone()) else {
            return;
        };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let buffer = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(buffer) = buffer else { return };
        let own_pq = self.present_queue.clone();
        let has_pq = own_pq.is_some();
        let on_present_queue = has_pq && !crate::present_queue::fallback_forced();
        // When the swap chain lives on PresentQueue and `fallback` routes FG lists
        // onto GRAPHICS, render strictly into `staging` (NEVER the DXGI back buffer!)
        // and acquire + wait on the double-buffered staging slot BEFORE recording.
        let staged = if let Some(own) = own_pq.as_deref()
            && !on_present_queue
        {
            let Some((staging, wait_fence)) = own.next_staging(&host.device, &buffer) else {
                crate::pacing::unpaced!(warn, "frame generation: skipping show (staging allocation failed or quarantined for PresentQueue fallback)");
                return;
            };
            if wait_fence != 0 && !host.with_queue(crate::queues::GRAPHICS, |g| own.wait_staging(g, wait_fence)) {
                crate::pacing::unpaced!(warn, "frame generation: skipping show (PresentQueue wait_staging failed or quarantined)");
                return;
            }
            Some(staging)
        } else {
            None
        };
        let back = staged.clone().unwrap_or_else(|| buffer.clone());
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport(size).is_none();
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let mut ingame = None;
        let queue = match &own_pq {
            Some(pq) if on_present_queue => crate::overlay::ingame::Queue::Present(pq),
            _ => crate::overlay::ingame::Queue::Graphics,
        };
        let mut warp = self.warp.take();
        let warp_batch = self.warp_batch.take();
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed == u64::MAX {
            self.warp = warp;
            self.warp_batch = warp_batch;
            return;
        }
        let fence = [completed, self.sent + 1];
        let mut record = |list: &ID3D12GraphicsCommandList| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                let warped = warp.as_mut().zip(warp_batch.as_ref()).and_then(|(warp, batch)| {
                    let (generated, fraction) = match shown {
                        Shown::Kept => (None, 1.0),
                        Shown::Generated(i) => (Some(source), (i + 1) as f64 / (f64::from(batch.generated) + 1.0)),
                    };
                    warp.record(host, list, fence, &pictures.kept, generated, &batch.copies.depth,
                        &batch.motion, fraction, batch.depth_inverted, whole.then_some(&back))
                });
                if skip_paced_picture(shown, warp_batch.is_some(), warped.is_some()) {
                    DROPPED.fetch_add(1, Relaxed);
                    return false;
                }
                let direct = matches!(warped, Some(framewarp::Output::Back));
                let (source, viewed) = match warped {
                    Some(framewarp::Output::Texture(output, format)) => (output, format),
                    _ => (source, DXGI_FORMAT(pictures.made_for.2)),
                };
                let copy = whole && viewed == format;
                crate::overlay::ingame::update_back_buffer(format);
                let plan = back_plan(BackWork {
                    copy: copy && !direct,
                    stretch: !copy && !direct,
                    layered: !pictures.over.is_empty(),
                    panel: crate::overlay::shown(),
                });
                for (step, at) in plan {
                    to(&mut state, at);
                    match step {
                        BackStep::Copy => list.CopyResource(&back, source),
                        BackStep::Stretch => {
                            crate::planes::record(host, list, &back, size, format, source, viewed, false);
                        }
                        BackStep::Layers => {
                            for (plane, viewed) in &pictures.over {
                                crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                            }
                        }
                        BackStep::Panel => panel = crate::overlay::record(host, list, &back, format, size[0], size[1]),
                        BackStep::Ingame => {
                            let tracked = crate::overlay::ingame::BackBuffer {
                                hdr: crate::hdr::hdr_active(),
                                resource: &back,
                                format,
                                width: size[0],
                                height: size[1],
                                state,
                            };
                            ingame = crate::overlay::ingame::record(host, list, tracked, queue);
                        }
                    }
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
            true
        };
        let run_outcome = if on_present_queue {
            self.run_on_present_queue(host, &mut record)
        } else {
            self.run(host, &mut record)
        };
        if let Some(pending) = ingame.take() {
            let sent = match run_outcome {
                RunOutcome::Submitted => crate::overlay::ingame::Sent::Submitted,
                RunOutcome::NotSubmitted => crate::overlay::ingame::Sent::NotSubmitted,
                RunOutcome::SignalFailed => crate::overlay::ingame::Sent::Unfenced,
            };
            crate::overlay::ingame::finish(host, Some(pending), sent);
        }
        // Retain all submitted resources (Warp depth/MV copies, pictures, panel,
        // staging, and back buffer) on BOTH Submitted and SignalFailed so input
        // pools cannot recycle live resources while an untracked list reads them.
        if run_outcome != RunOutcome::NotSubmitted {
            let warp_copies = warp_batch.as_ref().map(|batch| batch.copies.clone());
            self.hold_for_run(
                run_outcome,
                Box::new((
                    pictures.clone(),
                    warp_copies,
                    panel,
                    staged.clone(),
                    buffer.clone(),
                )),
            );
        }
        self.warp = warp;
        self.warp_batch = warp_batch;
        if run_outcome.submitted()
            && self.present(host, on_present_queue, staged.map(|s| (buffer, s)))
            && shown == Shown::Kept
        {
            self.last_kept = Some((Instant::now(), self.sent));
        }
    }

    fn present(
        &self,
        host: &Host,
        on_present_queue: bool,
        staged: Option<(ID3D12Resource, ID3D12Resource)>,
    ) -> bool {
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        let (sync_interval, flags) = crate::host::present_sync_and_flags(false);
        if let Some(own) = self.present_queue.as_deref() {
            let turn = own.present();
            if !on_present_queue {
                let Some((buffer, staging)) = staged.as_ref() else {
                    crate::pacing::unpaced!(warn, "frame generation: refusing Present on PresentQueue swap chain without staging");
                    return false;
                };
                let copied = host.with_queue(crate::queues::GRAPHICS, |g| {
                    turn.copy_to_back(&host.device, g, buffer, staging)
                });
                if !copied {
                    crate::pacing::unpaced!(warn, "frame generation: skipping Present after failed staging->backbuffer copy");
                    return false;
                }
            }
            // SAFETY: current buffer was written on PresentQueue (either directly or via copy_to_back).
            let hr = unsafe { self.swap_chain.Present(sync_interval, flags) };
            crate::host::presented(hr);
            crate::overlay::ingame::frame_presented_with(1);
            turn.presented();
            PRESENTED.fetch_add(1, Relaxed);
            return true;
        }
        // SAFETY: the swap chain is owned by GRAPHICS and the current buffer was written there;
        // `with_present` serializes Present calls without stalling graphics queue submissions (#100).
        let hr = host.with_present(|| unsafe { self.swap_chain.Present(sync_interval, flags) });
        crate::host::presented(hr);
        crate::overlay::ingame::frame_presented_with(1);
        PRESENTED.fetch_add(1, Relaxed);
        true
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture is shown now.
    fn catch_up(&mut self, host: &Host) {
        self.anchor = None;
        let waiting = std::mem::take(&mut self.waiting);
        for (_, shown) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept);
                }
            }
        }
    }

    /// Waits until every list of ours has run, returning an explicit
    /// [`crate::present_queue::DrainOutcome`]. Never treats `u64::MAX`
    /// (device removal) as completion, and recovers quarantined queues strictly
    /// via queue-local fences (`graphics_drain_fence` on `GRAPHICS`,
    /// `PresentQueue::idle` on `PresentQueue`) without ever signalling or
    /// rewinding the shared `self.fence`.
    fn wait(&mut self, host: Option<&Host>) -> crate::present_queue::DrainOutcome {
        use crate::present_queue::{DrainOutcome, classify_drain};
        // 1. Drain the shared fence up to `self.sent` (read-only on `self.fence`).
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fence.
        let mut completed = unsafe { self.fence.GetCompletedValue() };
        while completed != u64::MAX && completed < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
            completed = unsafe { self.fence.GetCompletedValue() };
        }
        let own_outcome = classify_drain(true, completed, self.sent);

        // 2. If GRAPHICS had an untracked post-execute Signal failure, drain it
        //    using the dedicated GRAPHICS-local `graphics_drain_fence`.
        let gfx_outcome = if self.quarantined_graphics {
            // SAFETY: our queue-local fence.
            let g_init = unsafe { self.graphics_drain_fence.GetCompletedValue() };
            if g_init == u64::MAX {
                DrainOutcome::DeviceRemoved
            } else if let Some(host) = host {
                let target = self.graphics_drain_sent + 1;
                let signalled = host
                    .with_queue(crate::queues::GRAPHICS, |g| unsafe {
                        g.Signal(&self.graphics_drain_fence, target)
                    })
                    .is_ok();
                if signalled {
                    self.graphics_drain_sent = target;
                    let g_until = Instant::now() + Duration::from_secs(2);
                    let mut g_done = unsafe { self.graphics_drain_fence.GetCompletedValue() };
                    while g_done != u64::MAX && g_done < target && Instant::now() < g_until {
                        std::thread::sleep(Duration::from_micros(200));
                        g_done = unsafe { self.graphics_drain_fence.GetCompletedValue() };
                    }
                    classify_drain(true, g_done, target)
                } else {
                    classify_drain(false, unsafe { self.graphics_drain_fence.GetCompletedValue() }, target)
                }
            } else {
                DrainOutcome::TimedOut
            }
        } else {
            DrainOutcome::Drained
        };

        // 3. Drain PresentQueue using its own queue-local `idle` fence (covers
        //    both normal queued presents and `quarantined_present_queue`).
        let pq_outcome = match self.present_queue.as_deref() {
            Some(q) => q.idle(),
            None if self.quarantined_present_queue => DrainOutcome::TimedOut,
            None => DrainOutcome::Drained,
        };

        let outcome = own_outcome.combine(gfx_outcome).combine(pq_outcome);
        if outcome == DrainOutcome::Drained {
            self.retiring.clear();
            self.quarantined_lists.clear();
            self.quarantined_objects.clear();
            self.quarantined_graphics = false;
            self.quarantined_present_queue = false;
        }
        outcome
    }

    /// Selects the next ping-pong picture slot (`active_slot ^ 1`) for a frame
    /// of this size and format, with `count` generated ones, and our copies for
    /// the planes `over` it. Returns `(slot_index, pictures, prior_read_fence)`.
    #[inline(never)]
    fn pictures_for(
        &mut self,
        size: [u32; 2],
        format: DXGI_FORMAT,
        count: usize,
        over: &[Over],
    ) -> Option<(usize, Arc<Pictures>, u64)> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        let slot_idx = self.active_slot ^ 1;
        if let Some(slot) = self.pictures[slot_idx]
            .as_ref()
            .filter(|s| s.pictures.made_for == key && s.pictures.generated.len() == count && s.pictures.over_for == over_for)
        {
            return Some((slot_idx, slot.pictures.clone(), slot.read_fence));
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures[slot_idx].replace(PictureSlot { pictures: made.clone(), read_fence: 0 }) {
            self.retire(Box::new(old.pictures));
        }
        Some((slot_idx, made, 0))
    }
}

/// Makes the feature `made` names (NGX's on `list`).
#[inline(never)]
fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let of = match made.generator {
        Generator::Skodar => None,
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        generator @ (Generator::Fsr | Generator::Ditto) => match crate::fsrfg::Context::make(
            generator.library(),
            [picture.0, picture.1],
            DXGI_FORMAT(picture.2),
            render,
            made.flags,
        ) {
            Ok(context) => Some(Of::Fsr(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "{} frame generation: {why}; the title's frames are presented as they are",
                    generator.name()
                );
                None
            }
        },
        Generator::Mvfg => match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => Some(Of::Mvfg(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
    };
    memory("right after the frame generation feature is made");
    let of = of?;
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Fsr(context) => {
            if made.generator == Generator::Fsr {
                *held(&FSR_RUNS) = Some(context.provider.clone());
            }
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "{} frame generation: context made",
                made.generator.name()
            );
        }
        Of::Mvfg(context) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            card_memory_mb = context.memory / (1 << 20),
            generated_each = generated_each(),
            "MVFG frame generation: context made"
        ),
    }
    Some(Feature { of, made_for: made })
}

/// Makes NGX's feature on `list` for pictures of `picture` and inputs of
/// `render`.
#[inline(never)]
fn make_ngx(list: &ID3D12GraphicsCommandList, picture: (u32, u32, i32), render: [u32; 2]) -> Option<NgxFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = %result_text(result), "DLSS frame generation: no parameter map");
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", picture.0);
    map.set_u32(c"Height", picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", render[0]);
    map.set_u32(c"DLSSG.InternalHeight", render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    crate::mfg::try_unlock_loaded_providers();
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open list of ours, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    crate::mfg::try_unlock_loaded_providers();
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        tracing::error!(
            result = %result_text(result),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        if refused_at_any_size(result) {
            give_up(
                Generator::Dlss,
                format_args!("NGX would not make the feature ({})", result_text(result)),
                || {
                    to_try(
                        Generator::Dlss,
                        crate::dlss::model_folder().is_some(),
                        dlssg_version,
                    )
                },
            );
        }
        return None;
    }
    Some(NgxFeature { handle: handle as usize, params: params as usize })
}

/// Whether NGX's `result` for making the frame generation feature says this
/// system cannot run it at any size or format (`FeatureNotSupported`,
/// `FeatureNotFound`): then it is given up for the run, where other refusals
/// are kept for the pictures they were for, as other ones may be made.
fn refused_at_any_size(result: u32) -> bool {
    matches!(result, 0xBAD0_0001 | 0xBAD0_0004)
}

/// What one of NGX's evaluations is told, besides its index.
struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: bool,
    count: u32,
    input_picture: &'a ID3D12Resource,
    /// Optional separate HUD-less tag for NGX's own recomposition.
    hudless: Option<&'a ID3D12Resource>,
}

/// NGX DLSS-G takes screen-normalized motion vectors and render-pixel jitter.
fn ngx_motion_params(
    vectors_scale: [f32; 2],
    vectors_size: [u32; 2],
    jitter: [f32; 2],
) -> [(&'static std::ffi::CStr, f32); 4] {
    let [mvec_x, mvec_y] = streamline_mvec_scale(vectors_scale, vectors_size);
    [
        (c"DLSSG.JitterOffsetX", jitter[0]),
        (c"DLSSG.JitterOffsetY", jitter[1]),
        (c"DLSSG.MvecScaleX", mvec_x),
        (c"DLSSG.MvecScaleY", mvec_y),
    ]
}

/// RGB10 carries PQ only when the swap chain is presenting HDR10.
fn ngx_color_buffers_hdr(format: DXGI_FORMAT, hdr_active: bool) -> bool {
    format == DXGI_FORMAT_R16G16B16A16_FLOAT || (format == DXGI_FORMAT_R10G10B10A2_UNORM && hdr_active)
}

#[cfg(test)]
#[test]
fn ngx_color_buffers_hdr_distinguishes_hdr10_from_sdr_rgb10() {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

    assert!(ngx_color_buffers_hdr(DXGI_FORMAT_R10G10B10A2_UNORM, true));
    assert!(!ngx_color_buffers_hdr(DXGI_FORMAT_R10G10B10A2_UNORM, false));
    assert!(ngx_color_buffers_hdr(DXGI_FORMAT_R16G16B16A16_FLOAT, false));
    assert!(ngx_color_buffers_hdr(DXGI_FORMAT_R16G16B16A16_FLOAT, true));
    assert!(!ngx_color_buffers_hdr(DXGI_FORMAT_R8G8B8A8_UNORM, true));
    assert!(!ngx_color_buffers_hdr(DXGI_FORMAT_R8G8B8A8_UNORM, false));
}

/// Evaluates NGX's generated frame `index` (from 1) on `list`; the result
/// code.
fn evaluate(list: &ID3D12GraphicsCommandList, e: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = crate::dlss::ngx() else { return 0xBAD0_0000 };
    let map = Map { params: e.feature.params as *mut Params, layout: ngx.layout };
    let (inputs, view) = (e.inputs, e.view);
    let to_clip = single(&view.to_clip);
    let from_clip = single(&view.from_clip);
    let identity = single(&[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
    let [right, up, forward, at] = view.axes();
    let _held = crate::dlss::lock();
    map.set_resource(c"DLSSG.Backbuffer", e.input_picture.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(
        c"DLSSG.HUDLess",
        e.hudless.map_or(std::ptr::null_mut(), |t| t.as_raw() as *mut c_void),
    );
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", e.pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", e.count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", e.clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", e.earlier_to_clip.as_ptr().cast());
    for (name, value) in ngx_motion_params(inputs.vectors_scale, inputs.vectors_size, inputs.jitter) {
        map.set_f32(name, value);
    }
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            map.set_f32(name, value);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(
        c"DLSSG.ColorBuffersHDR",
        u32::from(ngx_color_buffers_hdr(DXGI_FORMAT(e.pictures.made_for.2), crate::hdr::hdr_active())),
    );
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    map.set_u32(c"DLSSG.Reset", u32::from(e.reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    // The title's textures may be larger than the part a frame uses.
    for (base, size, used) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(size[0], used[0]);
        map.set_u32(size[1], used[1]);
    }
    // SAFETY: an open list of ours, a live feature and its map; the
    // matrices the map points to live until the call returns.
    unsafe { (ngx.evaluate)(list.as_raw(), e.feature.handle as *const c_void, map.params, std::ptr::null()) }
}

/// Why a generation failed where NGX's evaluation returned the failure
/// `result`.
fn evaluation_failure(result: u32) -> String {
    format!("an evaluation returned {}", result_text(result))
}

#[cfg(test)]
#[test]
fn a_failed_evaluation_names_its_result() {
    assert!(
        evaluation_failure(0xBAD0_0005)
            .starts_with("an evaluation returned 0xbad00005 (InvalidParameter: ")
    );
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
///
/// `to_try` gives what the player can do about it, if anything; it is asked
/// only where this is the call that gives the generator up.
#[inline(never)]
fn give_up(
    generator: Generator,
    why: std::fmt::Arguments,
    to_try: impl FnOnce() -> Option<String>,
) {
    let why = why.to_string();
    if GAVE_UP[generator.index()].set(why.clone()).is_ok() {
        let named = ASKED_GENERATOR.load(Relaxed) != 0;
        tracing::error!(
            "{}",
            give_up_line(generator, &why, named, to_try().as_deref())
        );
    }
}

/// The line that says `generator` is given up for the run: why, what
/// follows (`named`: a generator was asked for by name, so no other takes
/// over) and, on a line of its own, what to try.
fn give_up_line(generator: Generator, why: &str, named: bool, to_try: Option<&str>) -> String {
    let after = if named {
        "the title's frames are presented as they are"
    } else {
        "the other generator takes over where it can"
    };
    let to_try = to_try.map_or(String::new(), |what| format!("\n  to try: {what}"));
    format!(
        "{} frame generation is off for the rest of the run: {why}; {after}{to_try}",
        generator.name()
    )
}

/// Whether a generator is given up for the run, now that `failures` of its
/// generations failed in a row.
fn gives_up(failures: u32) -> bool {
    failures >= FAILURES_TO_GIVE_UP
}

/// Why a generator is given up after failures in a row, the last of them
/// for `why`.
fn failures_in_a_row(why: &str) -> String {
    format!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}")
}

/// What a player can try once `generator` is given up after failed
/// generations: for DLSS, whose failures are NGX's refusals, another model
/// or another generator. `folder_named` is as for [`models_place`];
/// `dlssg_version` gives what is said of the model's version
/// ([`dlssg_version`]), and is asked only for DLSS.
fn to_try(
    generator: Generator,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    (generator == Generator::Dlss).then(|| {
        format!(
            "another version of nvngx_dlssg.dll in {} ({}), or another generator: \
             LARP_FRAME_GENERATOR=fsr, mvfg or ditto, or the layer's menu (with none named, FSR takes over where it \
             can)",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

#[cfg(test)]
mod give_up_tests {
    use super::{
        FAILURES_TO_GIVE_UP, Generator, failures_in_a_row, give_up_line, gives_up, to_try,
    };

    #[test]
    fn a_generator_is_given_up_at_the_eighth_failure_in_a_row() {
        assert_eq!(FAILURES_TO_GIVE_UP, 8);
        assert!((0..8).all(|failures| !gives_up(failures)));
        assert!(gives_up(8) && gives_up(9));
    }

    #[test]
    fn the_reason_names_the_count_and_the_last_failure() {
        let why =
            failures_in_a_row("an evaluation returned 0xbad00005 (InvalidParameter: a parameter)");
        assert_eq!(
            why,
            "8 generations failed in a row, the last: an evaluation returned 0xbad00005 (InvalidParameter: a parameter)"
        );
    }

    #[test]
    fn what_to_try_is_said_for_dlss_with_the_models_version_and_the_other_generators() {
        let said = to_try(Generator::Dlss, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in the model folder LARP_DLSS_PATH (the nvngx_dlssg.dll loaded \
                 is version 310.2.1.0), or another generator"
            ),
            "{said}"
        );
        assert!(
            said.contains("with none named, FSR takes over where it can"),
            "{said}"
        );
        assert!(
            said.contains("LARP_FRAME_GENERATOR=fsr, mvfg or ditto"),
            "{said}"
        );
    }

    #[test]
    fn without_a_model_folder_what_to_try_names_the_programs_own() {
        let said = to_try(Generator::Dlss, false, || {
            "its version is not known".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in larp.exe's folder, as LARP_DLSS_PATH names no model folder (its \
                 version is not known), or another generator"
            ),
            "{said}"
        );
    }

    #[test]
    fn nothing_to_try_is_said_for_the_other_generators_and_no_file_is_read() {
        for generator in [Generator::Fsr, Generator::Mvfg, Generator::Ditto] {
            assert_eq!(
                to_try(generator, true, || panic!("the version was asked for")),
                None,
                "{generator:?}"
            );
        }
    }

    #[test]
    fn the_line_says_the_generator_why_and_what_follows() {
        assert_eq!(
            give_up_line(Generator::Fsr, "no fence", false, None),
            "FSR frame generation is off for the rest of the run: no fence; the other generator takes over where it can"
        );
        assert_eq!(
            give_up_line(Generator::Dlss, "no fence", true, None),
            "DLSS frame generation is off for the rest of the run: no fence; the title's frames are presented as they are"
        );
    }

    #[test]
    fn what_to_try_is_on_a_second_indented_line() {
        let line = give_up_line(
            Generator::Dlss,
            "8 failed, the last: 0xbad00005",
            true,
            Some("another model"),
        );
        let lines: Vec<&str> = line.lines().collect();
        assert_eq!(lines.len(), 2, "{line}");
        assert!(
            lines[0].contains("0xbad00005") && lines[0].ends_with("presented as they are"),
            "{line}"
        );
        assert_eq!(lines[1], "  to try: another model");
    }
}

/// Inputs gathered so far are let go: no present takes them.
fn forget_inputs() {
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
    }
    *held(&SUBMITTED) = None;
    held(&COPIES).clear();
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
#[inline(never)]
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    present_queue: Option<&Arc<crate::present_queue::PresentQueue>>,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    let warp = framewarp::wanted();
    if wanted == current && (wanted == 0 || running() == Some(generator)) && (!warp || presenting.is_some()) {
        return current;
    }
    if wanted == 0 && !warp {
        if let Some(p) = presenting.as_mut() {
            // The last frame's own picture before the caller presents this
            // one; only release GPU resources once both queues prove drained.
            p.catch_up(host);
            let drain = p.wait(Some(host));
            if drain == crate::present_queue::DrainOutcome::Drained {
                *presenting = None;
                PENDING_RETIRE.store(false, Relaxed);
            } else {
                PENDING_RETIRE.store(true, Relaxed);
                crate::pacing::unpaced!(
                    warn,
                    ?drain,
                    "frame generation: keeping GPU presenter resources alive after non-drained toggle-off; will retry retirement"
                );
            }
        } else {
            PENDING_RETIRE.store(false, Relaxed);
        }
        forget_inputs();
        set_generated_each(0);
        RUNNING.store(0, Relaxed);
        crate::pacing::unpaced!(info, "frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    // Defense-in-depth: if an earlier toggle-off drain is still pending, never
    // cancel PENDING_RETIRE or reuse an undrained/quarantined presenter.
    if PENDING_RETIRE.load(Relaxed) {
        if let Some(p) = presenting.as_mut() {
            if p.wait(Some(host)) == crate::present_queue::DrainOutcome::Drained {
                *presenting = None;
                PENDING_RETIRE.store(false, Relaxed);
            } else {
                crate::pacing::unpaced!(warn, "frame generation: deferring activation until prior presenter drains");
                return 0;
            }
        } else {
            PENDING_RETIRE.store(false, Relaxed);
        }
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, present_queue.cloned(), window) else {
                give_up(generator, format_args!("no fence"), || None);
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    set_generated_each(wanted);
    RUNNING.store(if wanted == 0 { 0 } else { generator.index() as u32 + 1 }, Relaxed);
    crate::pacing::unpaced!(
        info,
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
#[inline(never)]
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    present_queue: Option<&Arc<crate::present_queue::PresentQueue>>,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    // The frame's colour without the interface: this present's texture joins the
    // ring of textures the title presents, and the first copy submitted for it
    // since its last present, if any, is it (`crate::hudless`). Consumed
    // here whether or not this frame is generated: a copy of an earlier
    // frame's composite is never taken for a later one's.
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    // Retry draining & retiring a presenter kept alive by a prior timed-out toggle-off.
    // If drain still times out, keep PENDING_RETIRE set and defer any re-activation
    // instead of falling through to switch() on an undrained/quarantined presenter.
    if PENDING_RETIRE.load(Relaxed) {
        let mut presenting = held(&PRESENTING);
        match presenting.as_mut() {
            Some(p) => {
                if p.wait(Some(host)) == crate::present_queue::DrainOutcome::Drained {
                    *presenting = None;
                    PENDING_RETIRE.store(false, Relaxed);
                } else {
                    return false;
                }
            }
            None => PENDING_RETIRE.store(false, Relaxed),
        }
    }
    let warp_wanted = framewarp::wanted();
    // Do NOT return early while Skodar still reports driver-active (`RUNNING == Skodar`)
    // so a failed SetOptions(OFF) is retried on subsequent frames before any switch.
    if asked() == 0 && generated_each() == 0 && !warp_wanted && running() != Some(Generator::Skodar) {
        return false;
    }
    let hudless = crate::hudless::presented(&shown.texture);
    let (generator, count) = wanted();
    static CAP: Mutex<Option<DisplayCap>> = Mutex::new(None);
    let target = if count == 0 {
        (generator, 0)
    } else {
        (generator, held(&CAP).get_or_insert_with(DisplayCap::default).limit(swap_chain, count))
    };
    if target.0 == Generator::Skodar && crate::skodar::ready() {
        present_skodar(host, swap_chain, (shown, over, hudless), window, format, plain, target);
        return false;
    }
    if running() == Some(Generator::Skodar) {
        if !skodar_off_for_switch() {
            return false;
        }
        crate::reflex::provider_reset();
        *held(&SKODAR_EARLIER) = None;
        set_generated_each(0);
        RUNNING.store(0, Relaxed);
    }
    if target.1 == 0 && generated_each() == 0 && !warp_wanted {
        return false;
    }
    let mut presenting = held(&PRESENTING);
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, present_queue, (window, format), target);
    if each == 0 && !warp_wanted {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
        p.present_queue = present_queue.cloned();
    }
    // What still waits is shown in the window as it was when it was made.
    p.catch_up(host);
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        // 75/25 EMA (ported from AMER v5.2.3): smooths single-frame spikes so
        // generated frame spacing stays steady (`j95` reduction).
        p.interval = smooth_interval(p.interval, p.step);
    }
    let inputs = take_submitted();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        p.last_kept = None;
        p.anew = true;
        p.earlier = None;
        p.warp_earlier = None;
        p.warp_batch = None;
        if let Some(warp) = &mut p.warp { warp.invalidate(); }
        if warp_wanted { framewarp::idle(); }
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: inputs.render,
        flags: match generator {
            Generator::Dlss | Generator::Mvfg | Generator::Skodar => 0,
            Generator::Fsr | Generator::Ditto => {
                crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format)
            }
        },
    };
    if each > 0 && p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some((write_slot, pictures, slot_read_fence)) = p.pictures_for(size, format, each as usize, over) else {
        give_up(
            generator,
            format_args!("no textures for the generated frames"),
            || None,
        );
        return aside(p, failed);
    };
    p.warp_batch = None;
    let motion = inputs.late_input.map(|input| {
        let current = framewarp::Stamp { view, input };
        let prior = p.warp_earlier.replace(current);
        framewarp::Motion::new(prior.unwrap_or(current), current, &mut p.warp_omega, inputs.reset || prior.is_none())
    });
    let warp_camera = motion.filter(|m| m.current.input.gameplay);
    // In 2-plane mode (`!over.is_empty()`), `shown.texture` is already the clean
    // HUD-less scene plane, so fall back to it when `hudless` capture is absent (#109).
    let warp_source = hudless.as_deref().or_else(|| (!over.is_empty()).then_some(&shown.texture));
    let warp_capture = warp_camera.and(warp_source).filter(|color| {
        // SAFETY: a reference to the captured texture.
        let desc = unsafe { color.GetDesc() };
        desc.Width == u64::from(size[0]) && desc.Height == size[1] && Some(desc.Format) == crate::host::swap_format(format)
    });
    if each == 0 && warp_capture.is_none() {
        return aside(p, &STEPPED_ASIDE);
    }
    let mut warp = p.warp.take();
    if warp_capture.is_some() {
        // SAFETY: depth is a live copy referenced by inputs.
        let depth = unsafe { inputs.copies.depth.GetDesc().Format };
        if warp.as_ref().is_none_or(|warp| !warp.matches(size, format, inputs.render, depth)) {
            let can_replace = if let Some(old_warp) = warp.take() {
                let drain = p.wait(Some(host));
                if drain == crate::present_queue::DrainOutcome::Drained {
                    drop(old_warp);
                    true
                } else {
                    tracing::warn!(
                        ?drain,
                        "frame warp: keeping prior Warp context alive after non-drained resize/recreate"
                    );
                    p.quarantined_objects.push(Box::new(old_warp));
                    false
                }
            } else {
                true
            };
            if can_replace {
                warp = framewarp::Context::new(host, size, format, inputs.render, depth);
            }
        }
    } else if let Some(warp) = &mut warp {
        warp.invalidate();
    }
    let base_reset = p.anew || inputs.reset || p.earlier.is_none();
    let earlier = p.earlier.unwrap_or(view);
    let mut feature = p.feature.clone().filter(|f| each != 0 && f.made_for == wanted);
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    // The colour without the interface is only wanted where the interface is no
    // plane of the present ([`crate::hudless`]).
    let ordinary_hudless = hudless.as_deref().filter(|_| over.is_empty());
    let fence = [unsafe { p.fence.GetCompletedValue() }, p.sent + 1];
    let was_bare = p.was_bare;
    let mut bare_used = false;
    let mut prepared = false;
    let mut reset = base_reset;
    // Wait only on the target ping-pong slot's prior PresentQueue read (normally
    // frame N-2, already completed). When experimental Frame Warp is active,
    // keep the conservative wait on the previous slot's read as well because
    // `warp.prepare` and `warp.record` share context state.
    let wait_read = if warp.is_some() {
        slot_read_fence.max(p.active_read_fence())
    } else {
        slot_read_fence
    };
    let run_outcome = p.run_with_wait(host, wait_read, |list| {
        if each != 0 && feature.is_none() {
            made = Some(make_feature(list, wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(((warp, capture), motion)) = warp.as_mut().zip(warp_capture).zip(warp_camera.as_ref()) {
                prepared = warp.prepare(host, list, fence, capture, &pictures.kept, &inputs.copies.depth, motion, inputs.depth_inverted);
            }
            bare_used = prepared;
            reset |= bare_used != was_bare || warp_camera.is_some_and(|m| m.cut);
            let hudless = if bare_used { warp_capture } else { ordinary_hudless };
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                // The colour without the interface, read by the evaluation
                // (ours, a copy's destination at rest).
                if let Some(hudless) = hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                match &feature.of {
                    Of::Ngx(ngx) => {
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: &pictures,
                            inputs: &inputs,
                            view: &view,
                            clip_to_earlier: single(&view.clip_to_clip_of(&earlier)),
                            earlier_to_clip: single(&earlier.clip_to_clip_of(&view)),
                            reset,
                            count: each,
                            hudless: if bare_used { None } else { hudless },
                            input_picture: if bare_used { hudless.unwrap_or(&pictures.kept) } else { &pictures.kept },
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                failure = Some(evaluation_failure(result));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context) => {
                        // DittoSR's generation ignores the picture without the
                        // interface its configuration names, and moves all it is
                        // given: it is given that picture, and the interface is
                        // put back over its frame, unmoved ([`crate::mvfg::interface`]).
                        let bare = hudless.filter(|h| {
                            context.library() == crate::ffx::Library::Ditto && crate::mvfg::interface_ready() && {
                                let (a, b) = (h.GetDesc(), pictures.kept.GetDesc());
                                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
                            }
                        });
                        let [right, up, forward, position] = view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: if bare_used { hudless.unwrap_or(&pictures.kept) } else { bare.unwrap_or(&pictures.kept) },
                            output: &pictures.generated[0],
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless: if bare_used { None } else { hudless },
                        };
                        failure = context.generate(list, &frame).err();
                        if let (false, None, Some(bare)) = (bare_used, &failure, bare) {
                            let generated = &pictures.generated[..1];
                            if let Err(why) = crate::mvfg::interface(list, &pictures.kept, bare, generated, size, format) {
                                static SAID: AtomicBool = AtomicBool::new(false);
                                if !SAID.swap(true, Relaxed) {
                                    tracing::warn!("DittoSR frame generation: the interface not put back ({why})");
                                }
                            }
                        }
                    }
                    Of::Mvfg(context) => {
                        let frame = crate::mvfg::Frame {
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: if bare_used { hudless.unwrap_or(&pictures.kept) } else { &pictures.kept },
                            outputs: &pictures.generated,
                            size,
                            format,
                            render: inputs.vectors_size,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                        };
                        failure = context.generate(list, &frame).err();
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(hudless) = hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
        true
    });
    // What the list names, until it has run.
    if !prepared && let Some(warp) = warp.as_mut() {
        warp.invalidate();
    }
    let ran = run_outcome.submitted();
    p.warp = warp;
    p.was_bare = ran && bare_used;
    if ran && prepared && let Some(motion) = warp_camera {
        p.warp_batch = Some(WarpBatch { motion, copies: inputs.copies.clone(), depth_inverted: inputs.depth_inverted, generated: each });
    }
    if warp_wanted && p.warp_batch.is_none() { framewarp::idle(); }
    if run_outcome != RunOutcome::NotSubmitted {
        let over_textures: Vec<ID3D12Resource> = over.iter().map(|(plane, _)| plane.texture.clone()).collect();
        p.hold_for_run(
            run_outcome,
            Box::new((
                pictures.clone(),
                inputs.copies.clone(),
                feature.clone(),
                hudless.clone(),
                shown.texture.clone(),
                over_textures,
            )),
        );
    }
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                if run_outcome == RunOutcome::SignalFailed {
                    p.quarantined_objects.push(Box::new(old));
                } else {
                    p.retire(Box::new(old));
                }
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if ran {
        p.active_slot = write_slot;
        p.eval_sent = p.sent;
    } else {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(
            generator,
            format_args!("a list of ours did not run"),
            || None,
        );
        return aside(p, failed);
    }
    larp_core::flight::note_present_call();
    if each == 0 {
        p.earlier = Some(view);
        p.show(host, Shown::Kept);
        return true;
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 5] = [const { AtomicBool::new(false) }; 5];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if gives_up(p.failures) {
                give_up(
                    generator,
                    format_args!("{}", failures_in_a_row(&why)),
                    || {
                        to_try(
                            generator,
                            crate::dlss::model_folder().is_some(),
                            dlssg_version,
                        )
                    },
                );
            }
        }
        // The title's picture is in ours: shown from there, once.
        p.anew = true;
        p.earlier = None;
        p.show(host, Shown::Kept);
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    // A catch-up can have just shown the previous real picture. Do not
    // immediately overwrite it with Generated(0). Leave the submit thread
    // free and let the existing pacer handle that first slot too.
    let post_warp = p.warp_batch.is_some();
    let from_made = post_warp || pace_from_made();
    let kept = p.last_kept.take().map(|(at, value)| {
        // SAFETY: our fence. A pending copy cannot have been displayed yet.
        if from_made && unsafe { p.fence.GetCompletedValue() } < value { now } else { at }
    });
    if queue_pictures(&mut p.waiting, now, p.interval, each, kept) {
        if post_warp {
            p.waiting.push_front((now, Shown::Generated(0)));
        } else {
            p.show(host, Shown::Generated(0));
        }
    }
    // The last list is either the immediate copy or, for a deferred
    // first slot, the evaluation that produced the batch.
    p.anchor = from_made.then_some((p.sent, now));
    drop(presenting);
    wake_pacer();
    true
}

/// Queue one batch and return whether the caller should show its first
/// picture immediately. Keep the real picture within one title interval
/// even if the previous one was flushed by catch_up at this very present.
fn queue_pictures(
    waiting: &mut VecDeque<(Instant, Shown)>,
    now: Instant,
    interval: Duration,
    each: u32,
    kept: Option<Instant>,
) -> bool {
    let step = interval / (each + 1);
    let first = kept.map_or(now, |at| (at + step).max(now));
    let immediate = first == now;
    for k in u32::from(immediate)..each {
        waiting.push_back((first + step * k, Shown::Generated(k as usize)));
    }
    waiting.push_back((first + step * each, Shown::Kept));
    immediate
}

/// Skodar: the camera of the last frame given to Streamline (for how the
/// camera moved to the next); our lists for the colour without the
/// interface; and the textures it is drawn into, taken in turn (as the input
/// copies: Streamline reads them after the present) with the size and format
/// they were made for.
// Keep the submitted tags alive across the driver's asynchronous presents.
const SKODAR_KEEP: usize = 8;
type SkodarTags = (Arc<InputCopies>, Option<ID3D12Resource>);
static SKODAR_KEPT: Mutex<VecDeque<Option<SkodarTags>>> = Mutex::new(VecDeque::new());
static SKODAR_EARLIER: Mutex<Option<View>> = Mutex::new(None);
static SKODAR_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);
static SKODAR_HUDLESS: Mutex<Option<(Vec<ID3D12Resource>, usize, [u32; 2], i32)>> = Mutex::new(None);

/// The next of Skodar's textures for the colour without the interface, of
/// `window`'s size and `format`, render targets in [`PICTURE_REST`] between
/// uses. Made again when either changes; the ones before stay held where
/// they were given ([`SKODAR_KEPT`]).
fn skodar_hudless_texture(window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let mut slot = held(&SKODAR_HUDLESS);
    if slot.as_ref().is_none_or(|(_, _, w, f)| *w != window || *f != format.0) {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(window[0]),
            Height: window[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let made = (0..=SKODAR_KEEP).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        *slot = Some((made, 0, window, format.0));
    }
    let (textures, next, _, _) = slot.as_mut()?;
    let at = *next % textures.len();
    *next = at + 1;
    Some(textures[at].clone())
}

/// The colour without the interface for Skodar, drawn at the back buffer's
/// size into the next of its textures on a list of ours that runs before the
/// present: the title's picture where its interface lies over it in planes
/// of the present (`over`), else the copy the layer took before the title's
/// interface composite (`crate::hudless`); none where there is neither.
#[allow(clippy::too_many_arguments)]
fn skodar_hudless(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    copy: Option<&Arc<ID3D12Resource>>,
    window: [u32; 2],
    format: DXGI_FORMAT,
) -> Option<ID3D12Resource> {
    if over.is_empty() && copy.is_none() {
        return None;
    }
    let target = skodar_hudless_texture(window, format)?;
    let mut side = held(&SKODAR_SIDE);
    if side.is_none() {
        *side = Presenting::new(host, swap_chain, None, (window, format));
    }
    let p = side.as_mut()?;
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    let mut drawn = false;
    let run_outcome = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a shader's read or bracketed to where one does; the
        // layer's copy read from its state of rest and put back; our texture
        // from its state of rest, left in it.
        unsafe {
            list.ResourceBarrier(&[transition(&target, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            if !over.is_empty() {
                let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                crate::barriers::record_textures(list, &read);
                drawn = crate::planes::record(host, list, &target, window, format, &shown.texture, format, false);
                crate::barriers::record_textures(list, &unread);
            } else if let Some(copy) = copy {
                let viewed = copy.GetDesc().Format;
                list.ResourceBarrier(&[transition(copy, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
                drawn = crate::planes::record(host, list, &target, window, format, copy, viewed, false);
                list.ResourceBarrier(&[transition(copy, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
        }
        true
    });
    if run_outcome != RunOutcome::NotSubmitted {
        p.hold_for_run(run_outcome, Box::new((target.clone(), copy.cloned(), shown.texture.clone())));
    }
    (run_outcome.submitted() && drawn).then_some(target)
}

/// The title's camera for Skodar ([`crate::skodar::Camera`]) from its view
/// this frame and the frame before's (the same where there was none).
fn skodar_camera(view: &View, before: &View) -> crate::skodar::Camera {
    let [right, up, forward, position] = view.axes();
    crate::skodar::Camera {
        view_to_clip: single(&view.to_clip),
        clip_to_view: single(&view.from_clip),
        clip_to_prev_clip: single(&view.clip_to_clip_of(before)),
        prev_clip_to_clip: single(&before.clip_to_clip_of(view)),
        position,
        up,
        right,
        forward,
        near: view.near,
        far: view.far,
        fov: view.fov,
        aspect: view.aspect,
    }
}

fn skodar_reset(reset: bool, has_camera: bool, has_earlier_camera: bool) -> bool {
    reset || (has_camera && !has_earlier_camera)
}

/// [`present`] with Skodar: the frame's depth and motion vectors are tagged
/// (with the title's camera and the colour without the interface, where
/// there are) and Streamline's swap chain makes and paces the generated
/// frames at the host's own present. The
/// caller presents, through Streamline's proxy. (the
/// larp-framegen build's.)
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn present_skodar(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    (shown, over, hudless_copy): (&crate::resource::HostTexture, &[Over], Option<Arc<ID3D12Resource>>),
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    (generator, wanted): (Generator, u32),
) {
    {
        // Our own generator's pictures, if it ran, are let go first.
        let mut presenting = held(&PRESENTING);
        if presenting.is_some() {
            switch(&mut presenting, host, swap_chain, None, (window, format), (Generator::Fsr, 0));
        }
    }
    let _zone = larp_tracy::zone!("frame generation: Skodar present");
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = take_submitted();
    let (pending, count) = if plain { (0, 0) } else { crate::skodar::gated(wanted) };
    if count > 0 && inputs.is_none() {
        NO_INPUTS.fetch_add(1, Relaxed);
    }
    if plain && wanted > 0 {
        STEPPED_ASIDE.fetch_add(1, Relaxed);
    }
    if inputs.as_ref().is_some_and(|i| i.reset) {
        RESETS.fetch_add(1, Relaxed);
    }
    let mut earlier = held(&SKODAR_EARLIER);
    // The title's camera, as its viewport record gives it for the dispatch.
    let view = inputs.as_ref().and_then(|i| i.camera.as_ref().and_then(|camera| View::of(camera, i)));
    let camera = view.as_ref().map(|view| skodar_camera(view, earlier.as_ref().unwrap_or(view)));
    // The colour without the interface, only where frames are generated.
    let hudless = if pending > 0 && inputs.is_some() {
        skodar_hudless(host, swap_chain, shown, over, hudless_copy.as_ref(), window, format)
    } else {
        None
    };
    let frame = inputs.as_ref().map(|i| crate::skodar::Frame {
        depth: &i.copies.depth,
        vectors: &i.copies.vectors,
        render: i.render,
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: skodar_reset(i.reset, camera.is_some(), earlier.is_some()),
        planes: i.planes,
        fov: i.fov,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        camera,
        hudless: hudless.as_ref().map(|t| (t, PICTURE_REST.0 as u32)),
    });
    let on = crate::skodar::present(crate::reflex::presenting(), frame.as_ref(), window, SKODAR_BUFFERS, (pending, count), plain);
    // The camera generated from, for the next frame; none after a frame not
    // generated to (the next starts anew).
    *earlier = if on { view } else { None };
    drop(earlier);
    // What Streamline was given outlives its work on the card
    // ([`SKODAR_KEPT`]).
    {
        let mut kept = held(&SKODAR_KEPT);
        kept.push_back(inputs.as_ref().map(|i| (i.copies.clone(), hudless.clone())));
        while kept.len() > SKODAR_KEEP {
            kept.pop_front();
        }
    }
    // Asked for and Streamline there: the count stands from now, so the
    // next frames' depth and motion vectors are copied ([`dispatched`]);
    // Streamline turns on at the first present that tags them.
    // Base RUNNING and generated count on confirmed driver-active state (`on` ==
    // `given.on`): if SetOptions(OFF) failed during user toggle-off (`count == 0`
    // while `on == true`), keep RUNNING == Skodar so subsequent frames retry OFF
    // before any generator switch.
    let each = if on {
        if count > 0 {
            count.min(crate::skodar::generating().max(1))
        } else {
            crate::skodar::generating().max(1)
        }
    } else if wanted > 0 && crate::skodar::ready() {
        wanted
    } else {
        0
    };
    let index = generator.index();
    if on {
        GENERATED[index].fetch_add(u64::from(each), Relaxed);
    } else if count > 0 && inputs.is_some() {
        FAILED[index].fetch_add(1, Relaxed);
    }
    let before = set_generated_each(each);
    RUNNING.store(if on || each > 0 { index as u32 + 1 } else { 0 }, Relaxed);
    say_generated_each(before, each, on);
}

#[inline(never)]
fn say_generated_each(before: u32, each: u32, on: bool) {
    if before == each || crate::pacing::active() {
        return;
    }
    tracing::info!(generated_each = each, streamline_on = on, "Skodar frame generation: {each} generated to each frame of the title");
}

#[cfg(test)]
#[test]
fn a_skodar_count_change_reaches_the_real_writer_only_while_the_cap_is_off() {
    use crate::pacing::CapRequest;
    larp_core::logging::init();
    let _one = crate::pacing::testing::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let cycle = || {
        crate::pacing::counting::allocations(|| {
            for each in 0..8 {
                say_generated_each(each % 2, (each + 1) % 2, true);
            }
        })
        .1
    };
    let mut counted = Vec::with_capacity(2);
    for cap in [CapRequest::Auto, CapRequest::Off] {
        crate::pacing::testing::force(Some(cap));
        let silent = tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), cycle);
        counted.push((cap, silent, cycle()));
    }
    crate::pacing::testing::force(None);
    let [(auto, auto_silent, auto_written), (off, off_silent, off_written)] = counted[..] else { panic!("{counted:?}") };
    assert_eq!((auto, off), (CapRequest::Auto, CapRequest::Off));
    assert_eq!(auto_written, auto_silent, "{counted:?}");
    assert!(off_written >= off_silent + 8, "{counted:?}");
}

#[inline(never)]
fn skodar_off_for_switch() -> bool {
    let off = crate::skodar::resizing();
    if !off {
        crate::pacing::unpaced!(warn, "frame generation: Skodar disable failed during generator switch; keeping Skodar state and retrying next frame");
    }
    off
}

#[inline(never)]
fn skodar_off_for_resize() -> bool {
    let off = crate::skodar::resizing();
    if !off {
        crate::pacing::unpaced!(warn, "frame generation: deferring resize/replacement because Skodar DLSS-G disable failed");
    }
    off
}

#[cfg(test)]
#[test]
fn a_skodar_off_refused_in_its_backoff_reaches_the_real_writer_only_while_the_cap_is_off() {
    let _one = crate::pacing::testing::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::pacing::testing::reset();
    let counted = crate::skodar::testing::in_resize_off_backoff(|| {
        crate::slfg::tests::allocations_per_site([
            || (0..8).for_each(|_| assert!(!skodar_off_for_switch())),
            || (0..8).for_each(|_| assert!(!skodar_off_for_resize())),
        ])
    });
    let [(auto, auto_silent, auto_written), (off, off_silent, off_written)] = counted[..] else { panic!("{counted:?}") };
    assert_eq!((auto, off), (crate::pacing::CapRequest::Auto, crate::pacing::CapRequest::Off));
    assert_eq!(auto_written, auto_silent, "{counted:?}");
    for (written, silent) in off_written.into_iter().zip(off_silent) {
        assert!(written >= silent + 8, "{counted:?}");
    }
}

/// The swap chain's buffers are about to be made again (or its window replaced):
/// drains all FG, Frame Warp, Skodar helper, and dedicated `PresentQueue` work
/// before releasing GPU resources. Returns [`crate::present_queue::DrainOutcome`];
/// on `TimedOut`, pending GPU/Warp resources stay alive so callers can defer
/// `ResizeBuffers` / teardown safely. When `replacing_window` is true and drain
/// succeeds, drops `PRESENTING` and `SKODAR_SIDE` so no stale swap-chain COM ref
/// outlives the old presenter.
#[inline(never)]
pub(crate) fn before_resize(
    host: &Host,
    pq: Option<&crate::present_queue::PresentQueue>,
    replacing_window: bool,
) -> crate::present_queue::DrainOutcome {
    use crate::present_queue::DrainOutcome;
    display_changed();
    if !skodar_off_for_resize() {
        return DrainOutcome::TimedOut;
    }
    crate::reflex::provider_reset();
    *held(&SKODAR_EARLIER) = None;
    let mut overall = DrainOutcome::Drained;
    {
        let mut side = held(&SKODAR_SIDE);
        if let Some(p) = side.as_mut() {
            let side_drain = p.wait(Some(host));
            overall = overall.combine(side_drain);
            if side_drain == DrainOutcome::Drained && replacing_window {
                *side = None;
            }
        }
    }
    if overall != DrainOutcome::Drained {
        return overall;
    }
    let mut presenting = held(&PRESENTING);
    if let Some(p) = presenting.as_mut() {
        DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
        p.waiting.clear();
        p.last_kept = None;
        p.anchor = None;
        p.anew = true;
        p.earlier = None;
        // Wait on BOTH FG fence and dedicated PresentQueue BEFORE touching
        // `p.warp`, `p.warp_batch`, or `p.warp_earlier`!
        let mut fg_drain = p.wait(Some(host));
        if let Some(own) = pq
            && p.present_queue
                .as_deref()
                .is_none_or(|bound| !std::ptr::eq(bound, own))
        {
            fg_drain = fg_drain.combine(own.idle());
        }
        overall = overall.combine(fg_drain);
        if overall == DrainOutcome::Drained {
            p.warp_batch = None;
            p.warp_earlier = None;
            p.warp = None;
            if replacing_window {
                *presenting = None;
                PENDING_RETIRE.store(false, Relaxed);
            }
        }
        return overall;
    }
    drop(presenting);
    if let Some(own) = pq {
        overall = overall.combine(own.idle());
    }
    overall
}

/// Whether the steps between shown pictures start when the card has made
/// the first generated one (`LARP_FG_PACE_MADE`, on unless `0`) or at the
/// title's present, as before.
fn pace_from_made() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FG_PACE_MADE").map_or(true, |v| v.trim() != "0"))
}

/// Clamps a measured title frame step before smoothing into `Presenting::interval`.
fn clamp_step(step: Duration) -> Duration {
    step.clamp(Duration::from_millis(4), Duration::from_millis(160))
}

/// 75/25 EMA smoothing of the title frame interval (`(previous * 3 + step) / 4`).
fn smooth_interval(previous: Duration, step: Duration) -> Duration {
    (previous * 3 + clamp_step(step)) / 4
}

/// Maximum fence-wait / schedule-shift budget for `pacer()`'s anchor.
///
/// `present()` queues `Shown::Kept` at `interval * each / (each + 1)` after the
/// title's present, and `pacer()` adds the anchor shift to every waiting entry.
/// For an immediate first picture, capping the GPU shift at one slot minus a margin keeps
/// `Kept` strictly ahead of the next title present at 2x, 3x, and 4x.
fn anchor_wait_cap(interval: Duration, each: u32) -> Duration {
    let slot = interval / (each.max(1) + 1);
    let margin = Duration::from_millis(1).min(slot / 4);
    slot.saturating_sub(margin)
}

fn anchor_shift(front: Option<&(Instant, Shown)>, since: Instant, gpu_delay: Duration) -> Duration {
    match front {
        Some((first, Shown::Generated(0))) => gpu_delay.saturating_sub(first.duration_since(since)),
        _ => gpu_delay,
    }
}

/// The thread that shows the pictures that wait, each at its time.
/// Condvar fallback wait used when `PacerTimer` creation is unavailable.
///
/// ALWAYS releases `mutex` (via `condvar.wait_timeout`, unlocked spin-tail, or
/// explicit unlock+yield) so anchor polling (`allow_spin == false`) and
/// changed deadlines can NEVER busy-loop while holding `PRESENTING`.
fn wait_without_timer<'a, T>(
    mutex: &'a Mutex<T>,
    condvar: &std::sync::Condvar,
    guard: std::sync::MutexGuard<'a, T>,
    deadline: Instant,
    spin_margin: Duration,
    allow_spin: bool,
    still_target: impl Fn(&T) -> bool,
) -> std::sync::MutexGuard<'a, T> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if !allow_spin {
        // Anchor polling (e.g. now + 500 us): never subtract spin_margin, and
        // always release the mutex even if `rem` is already zero.
        return if !rem.is_zero() {
            condvar.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner()).0
        } else {
            drop(guard);
            std::thread::yield_now();
            mutex.lock().unwrap_or_else(|e| e.into_inner())
        };
    }
    let sleep_for = rem.saturating_sub(spin_margin);
    let mut released = false;
    let guard = if !sleep_for.is_zero() {
        released = true;
        condvar.wait_timeout(guard, sleep_for).unwrap_or_else(|e| e.into_inner()).0
    } else {
        guard
    };
    let now = Instant::now();
    if now < deadline {
        if !spin_margin.is_zero() && still_target(&guard) {
            drop(guard);
            while Instant::now() < deadline {
                std::hint::spin_loop();
            }
            return mutex.lock().unwrap_or_else(|e| e.into_inner());
        }
        return condvar
            .wait_timeout(guard, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    if !released {
        drop(guard);
        std::thread::yield_now();
        return mutex.lock().unwrap_or_else(|e| e.into_inner());
    }
    guard
}

#[test]
fn condvar_fallback_anchor_poll_always_releases_presenter_mutex() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    let mutex = Mutex::new(Some(Instant::now() + Duration::from_secs(10)));
    let cv = std::sync::Condvar::new();
    let acquired = AtomicBool::new(false);
    let entered = AtomicBool::new(false);

    std::thread::scope(|scope| {
        let m = &mutex;
        let c = &cv;
        let acq = &acquired;
        let ent = &entered;
        let waiter = scope.spawn(move || {
            let mut g = m.lock().unwrap();
            ent.store(true, SeqCst);
            for _ in 0..8 {
                let anchor_deadline = Instant::now() + Duration::from_micros(500);
                g = wait_without_timer(
                    m,
                    c,
                    g,
                    anchor_deadline,
                    Duration::from_micros(750),
                    false,
                    |front| *front == Some(anchor_deadline),
                );
                if acq.load(SeqCst) {
                    break;
                }
            }
        });
        while !entered.load(SeqCst) {
            std::thread::yield_now();
        }
        let _title = mutex.lock().unwrap();
        acquired.store(true, SeqCst);
        drop(_title);
        cv.notify_one();
        waiter.join().unwrap();
    });
    assert!(acquired.load(SeqCst));

    let g = mutex.lock().unwrap();
    let stale_deadline = Instant::now() + Duration::from_micros(200);
    let _g2 = wait_without_timer(
        &mutex,
        &cv,
        g,
        stale_deadline,
        Duration::from_micros(750),
        true,
        |front| *front == Some(stale_deadline),
    );
}

fn pacer() {
    crate::host::frame_thread();
    // HIGHEST (+2): matches `larp-rawinput` and stays above `larp-heap-ahead`
    // (+1) and normal/wake-boosted worker threads so the half-frame fence check
    // and `Shown::Kept` flip are never jittered by background work.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let Some(host) = crate::host::host() else { return };
    let wake = *PACER_WAKE.get_or_init(|| {
        // SAFETY: unnamed, initially unsignaled auto-reset event, owned for the process lifetime.
        unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize
        }
    });
    let timer = (wake != 0).then(PacerTimer::new).flatten();
    let wait = |guard: std::sync::MutexGuard<'static, Option<Presenting>>, deadline: Instant, allow_spin: bool| {
        if let Some(timer) = &timer {
            drop(guard);
            timer.wait(deadline, wake, allow_spin);
            held(&PRESENTING)
        } else {
            wait_without_timer(
                &PRESENTING,
                &WAITING,
                guard,
                deadline,
                fg_spin_margin(),
                allow_spin,
                |state| state.as_ref().and_then(|p| p.waiting.front().map(|(at, _)| *at)) == Some(deadline),
            )
        }
    };
    let mut presenting = held(&PRESENTING);
    loop {
        // The first generated picture not yet made: once the card has made
        // it, the pictures that wait move by the time that took, so that
        // each follows the one before by a whole step. Driven by a zero-CPU
        // D3D12 fence completion event (`SetEventOnCompletion`) capped at
        // `anchor_wait_cap` (`interval / (each + 1) - margin`) so the pacer
        // wakes immediately on GPU completion without busy-spinning at
        // THREAD_PRIORITY_HIGHEST.
        if let Some(p) = presenting.as_mut()
            && let Some((value, since)) = p.anchor
        {
            // SAFETY: our fence.
            let completed = unsafe { p.fence.GetCompletedValue() };
            let made = completed == u64::MAX || completed >= value;
            let took = since.elapsed();
            let most = anchor_wait_cap(p.interval, generated_each());
            if made || took >= most {
                p.anchor = None;
                // A late Kept and GPU evaluation can overlap. Pay only
                // the part of the GPU delay beyond the reserved slot.
                let shift = anchor_shift(p.waiting.front(), since, took.min(most));
                for (at, _) in p.waiting.iter_mut() {
                    *at += shift;
                }
            } else if let Some(timer) = &timer {
                let fence = p.fence.clone();
                let anchor_deadline = since + most;
                drop(presenting);
                timer.wait_fence(&fence, value, anchor_deadline, wake);
                presenting = held(&PRESENTING);
                continue;
            } else {
                presenting = wait(presenting, Instant::now() + Duration::from_micros(500), false);
                continue;
            }
        }
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _)| *at));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    wait(presenting, at, true)
                } else {
                    if let Some(p) = presenting.as_mut()
                        && let Some((shown, skipped)) = take_due(&mut p.waiting, now)
                    {
                        if skipped != 0 { DROPPED.fetch_add(skipped, Relaxed); }
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        p.show(host, shown);
                    }
                    presenting
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg, ditto, skodar] = Generator::ALL.map(|g| g.index());
    for (name, index) in [("MVFG", mvfg), ("DittoSR", ditto), ("Skodar", skodar)] {
        tracing::debug!(
            "  frame generation by {name}: per second {:.1} frames generated; per frame of the title {:.2} failed; \
             since the start {} contexts made",
            per_second(take(&GENERATED[index])),
            take(&FAILED[index]) / frames,
            FEATURES[index].load(Relaxed),
        );
    }
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} DLSS features and {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}


/// The frames asked to be generated to each of the title's (0 off, up to
/// five), for Streamline's frame generation (`crate::slfg`), which says
/// itself what the card gives.
pub(crate) fn asked_count() -> u32 {
    asked()
}

/// A frame's inputs for Streamline's frame generation: the copies of its
/// depth and motion vectors and what its constants are made of.
pub(crate) struct ForStreamline {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    /// Whether the camera came from the title's viewport record (else a
    /// projection of the dispatch's planes and field of view, the camera's
    /// motion left to the motion vectors).
    pub camera: bool,
    view: View,
    earlier: View,
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    reset: bool,
    depth_inverted: bool,
    vectors_jittered: bool,
    /// Held until a later present (the copies the tags name).
    pub keep: Box<dyn std::any::Any + Send>,
}

/// The view of the last frame given to Streamline, and whether it was the
/// title's camera.
static SL_EARLIER: Mutex<Option<(View, bool)>> = Mutex::new(None);

/// `LARP_FG_CAMERA=real` (default) passes exact left-handed per-frame title
/// camera transforms to Streamline DLSS-G; `LARP_FG_CAMERA=projection` leaves
/// camera motion solely to motion vectors (v1.2.6-rc.1 fallback).
fn streamline_use_camera() -> bool {
    static REAL: OnceLock<bool> = OnceLock::new();
    *REAL.get_or_init(|| {
        !std::env::var("LARP_FG_CAMERA")
            .ok()
            .as_deref()
            .map(|v| v.trim().to_ascii_lowercase())
            .is_some_and(|v| matches!(v.as_str(), "projection" | "static" | "identity" | "0" | "off"))
    })
}

impl View {
    /// No camera record: the camera at the origin looking down `+Z`
    /// (left-handed), with the dispatch's planes, field of view and render
    /// size's aspect.
    pub(crate) fn projection_only(planes: [f32; 2], fov: f32, render: [u32; 2], depth_inverted: bool) -> Option<View> {
        if planes.iter().any(|p| p.is_nan()) || render.contains(&0) {
            return None;
        }
        let near = f64::from(planes[0].min(planes[1]));
        let far = f64::from(planes[0].max(planes[1]));
        let aspect = f64::from(render[0]) / f64::from(render[1]);
        let (to_clip, from_clip, far_clamped) = perspective_lh(near, far, f64::from(fov), aspect, depth_inverted)?;
        let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        Some(View {
            to_world: identity,
            from_world: identity,
            to_clip,
            from_clip,
            near: near as f32,
            far: far_clamped,
            fov,
            aspect: aspect as f32,
        })
    }
}

fn take_streamline_submitted<T>(
    submitted: &Mutex<Option<Option<T>>>,
    earlier: &Mutex<Option<(View, bool)>>,
) -> Option<T> {
    let inputs = held(submitted).take().flatten();
    if inputs.is_none() {
        *held(earlier) = None;
    }
    inputs
}

fn step_streamline_earlier(
    earlier_slot: &mut Option<(View, bool)>,
    view: View,
    camera: bool,
    reset: bool,
) -> Option<View> {
    // A change between the title's camera and projection-only, or an explicit
    // or carried reset (such as a missed upscale), starts anew.
    let earlier = (!reset)
        .then_some(*earlier_slot)
        .flatten()
        .filter(|(_, was)| *was == camera)
        .map(|(v, _)| v);
    *earlier_slot = Some((view, camera));
    earlier
}

/// The inputs of the frame last submitted, taken (each frame's once), for
/// Streamline's frame generation. Always consumes the submitted frame even
/// while generation is off so stale inputs do not leak across toggles.
pub(crate) fn for_streamline(enabled: bool) -> Option<ForStreamline> {
    let inputs = take_streamline_submitted(&SUBMITTED, &SL_EARLIER)?;
    if !enabled {
        *held(&SL_EARLIER) = None;
        return None;
    }
    for (size, (width, height, _)) in [inputs.render, inputs.vectors_size].into_iter().zip(inputs.copies.made_for) {
        if size.contains(&0) || u64::from(size[0]) > width || size[1] > height {
            *held(&SL_EARLIER) = None;
            return None;
        }
    }
    if !inputs.jitter.iter().chain(&inputs.vectors_scale).all(|v| v.is_finite()) {
        *held(&SL_EARLIER) = None;
        return None;
    }
    let recorded = streamline_use_camera()
        .then(|| inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)))
        .flatten();
    let camera = recorded.is_some();
    let Some(view) = recorded.or_else(|| View::projection_only(inputs.planes, inputs.fov, inputs.render, inputs.depth_inverted)) else {
        NO_CAMERA.fetch_add(1, Relaxed);
        *held(&SL_EARLIER) = None;
        return None;
    };
    let mut earlier_slot = held(&SL_EARLIER);
    let earlier = step_streamline_earlier(&mut earlier_slot, view, camera, inputs.reset);
    drop(earlier_slot);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    Some(ForStreamline {
        depth: inputs.copies.depth.clone(),
        vectors: inputs.copies.vectors.clone(),
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        camera,
        view,
        earlier: earlier.unwrap_or(view),
        jitter: inputs.jitter,
        vectors_scale: inputs.vectors_scale,
        reset: inputs.reset || earlier.is_none(),
        depth_inverted: inputs.depth_inverted,
        vectors_jittered: inputs.vectors_jittered,
        keep: Box::new(inputs.copies.clone()),
    })
}

impl ForStreamline {
    /// Streamline's common constants of the frame in exact left-handed
    /// row-vector layout: real per-frame camera transforms + clip-to-clip
    /// reprojection when the title's camera is available, and clean history
    /// resets across resolution or mode changes.
    pub(crate) fn constants(&self, reset_history: bool) -> crate::slfg::abi::Constants {
        use crate::slfg::abi;
        let [right, up, forward, at] = self.view.axes();
        let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let (clip_to_prev, prev_to_clip) = if self.camera {
            (
                single(&self.view.clip_to_clip_of(&self.earlier)),
                single(&self.earlier.clip_to_clip_of(&self.view)),
            )
        } else {
            (identity, identity)
        };
        abi::Constants {
            base: abi::BaseStructure::new(abi::CONSTANTS, 2),
            camera_view_to_clip: single(&self.view.to_clip),
            clip_to_camera_view: single(&self.view.from_clip),
            clip_to_lens_clip: identity,
            clip_to_prev_clip: clip_to_prev,
            prev_clip_to_clip: prev_to_clip,
            jitter_offset: self.jitter,
            mvec_scale: streamline_mvec_scale(self.vectors_scale, self.vectors_size),
            camera_pinhole_offset: [0.0, 0.0],
            camera_pos: at,
            camera_up: up,
            camera_right: right,
            camera_fwd: forward,
            camera_near: self.view.near,
            camera_far: self.view.far,
            camera_fov: self.view.fov,
            camera_aspect_ratio: self.view.aspect,
            motion_vectors_invalid_value: f32::MAX, // Streamline's INVALID_FLOAT.
            depth_inverted: abi::boolean(self.depth_inverted),
            camera_motion_included: abi::TRUE,
            motion_vectors_3d: abi::FALSE,
            reset: abi::boolean(self.reset || reset_history),
            orthographic_projection: abi::FALSE,
            motion_vectors_dilated: abi::FALSE,
            motion_vectors_jittered: abi::boolean(self.vectors_jittered),
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

#[cfg(test)]
mod camera_math_tests {
    use super::{M4, View, mul, ngx_motion_params, perspective_lh, skodar_reset};

    #[test]
    fn ngx_motion_params_normalize_scale_and_keep_pixel_jitter() {
        let size = [2560, 1440];
        let jitter = [0.25, -0.375];
        assert_eq!(ngx_motion_params([2560.0, 1440.0], size, jitter), [
            (c"DLSSG.JitterOffsetX", 0.25),
            (c"DLSSG.JitterOffsetY", -0.375),
            (c"DLSSG.MvecScaleX", 1.0),
            (c"DLSSG.MvecScaleY", 1.0),
        ]);
        assert_eq!(ngx_motion_params([-1280.0, 720.0], size, jitter).map(|(_, value)| value), [
            0.25, -0.375, -0.5, 0.5,
        ]);
    }

    #[test]
    fn skodar_resets_on_dispatch_reset_or_first_title_camera() {
        for has_earlier_camera in [false, true] {
            assert!(!skodar_reset(false, false, has_earlier_camera));
            assert!(skodar_reset(true, false, has_earlier_camera));
            assert!(skodar_reset(true, true, has_earlier_camera));
        }
        assert!(skodar_reset(false, true, false));
        assert!(!skodar_reset(false, true, true));
    }

    fn mul_vec(v: [f64; 4], m: &M4) -> [f64; 4] {
        [0, 1, 2, 3].map(|j| (0..4).map(|k| v[k] * m[k][j]).sum())
    }

    #[test]
    fn perspective_lh_maps_positive_z_depth_and_inverts_cleanly() {
        let near = 0.2;
        let aspect = 2560.0 / 1440.0;
        for far in [900.0, f64::INFINITY, f64::from(f32::MAX)] {
            for inverted in [false, true] {
                let (to_clip, from_clip, far_clamped) =
                    perspective_lh(near, far, 1.0, aspect, inverted).expect("valid lh projection");
                assert!(far_clamped.is_finite());
                assert_eq!(to_clip[2][3], 1.0, "LH row-vector projection must set w = +z");
                assert_eq!(from_clip[3][2], 1.0, "LH inverse projection must reconstruct +z");
                let depth = |z: f64| to_clip[2][2] + to_clip[3][2] / z;
                let near_ndc = if inverted { 1.0 } else { 0.0 };
                assert!((depth(near) - near_ndc).abs() < 1e-9);
                assert!((depth(far) - (1.0 - near_ndc)).abs() < 1e-9);
                // Unproject a mid-depth point and verify +Z forward sign.
                let z_mid = 10.0;
                let clip = mul_vec([0.0, 0.0, z_mid, 1.0], &to_clip);
                let ndc = [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3], 1.0];
                let unproj = mul_vec(ndc, &from_clip);
                let view_z = unproj[2] / unproj[3];
                assert!((view_z - z_mid).abs() < 1e-6, "expected +10.0, got {view_z}");
                // Exact matrix inverse.
                let id = mul(&to_clip, &from_clip);
                for (i, row) in id.iter().enumerate() {
                    for (j, &v) in row.iter().enumerate() {
                        assert!((v - f64::from(i == j)).abs() < 1e-9);
                    }
                }
            }
        }
    }

    #[test]
    fn lh_real_camera_reprojects_world_point_across_rotation_and_translation() {
        let make_view = |yaw: f64, pos: [f64; 3]| {
            let (s, c) = yaw.sin_cos();
            let right = [c, 0.0, -s];
            let up = [0.0, 1.0, 0.0];
            let forward = [s, 0.0, c];
            let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            let to_world = [
                [right[0], right[1], right[2], 0.0],
                [up[0], up[1], up[2], 0.0],
                [forward[0], forward[1], forward[2], 0.0],
                [pos[0], pos[1], pos[2], 1.0],
            ];
            let from_world = [
                [right[0], up[0], forward[0], 0.0],
                [right[1], up[1], forward[1], 0.0],
                [right[2], up[2], forward[2], 0.0],
                [-dot(pos, right), -dot(pos, up), -dot(pos, forward), 1.0],
            ];
            let (to_clip, from_clip, far) = perspective_lh(0.15, 5000.0, 1.0, 16.0 / 9.0, true).unwrap();
            View { to_world, from_world, to_clip, from_clip, near: 0.15, far, fov: 1.0, aspect: 16.0 / 9.0 }
        };
        let prev = make_view(0.0, [0.0, 2.0, 0.0]);
        let curr = make_view(0.12, [0.5, 2.1, 0.8]);
        let world_pt = [3.0, 1.5, 18.0, 1.0];
        let project = |v: &View| {
            let c = mul_vec(mul_vec(world_pt, &v.from_world), &v.to_clip);
            [c[0] / c[3], c[1] / c[3], c[2] / c[3]]
        };
        let prev_ndc = project(&prev);
        let curr_ndc = project(&curr);
        let reproj = mul_vec([curr_ndc[0], curr_ndc[1], curr_ndc[2], 1.0], &curr.clip_to_clip_of(&prev));
        let reproj_ndc = [reproj[0] / reproj[3], reproj[1] / reproj[3], reproj[2] / reproj[3]];
        for i in 0..3 {
            assert!((reproj_ndc[i] - prev_ndc[i]).abs() < 1e-6, "axis {i}: {reproj_ndc:?} vs {prev_ndc:?}");
        }
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::{Duration, Instant, Shown, VecDeque, anchor_shift, anchor_wait_cap, clamp_step, queue_pictures, take_due};

    #[test]
    fn late_real_gets_a_slot_across_the_batch_boundary() {
        let real = Instant::now();
        let us = Duration::from_micros;
        let mut q = VecDeque::new();
        // Old schedule presented Generated(0) just 100 us after Kept.
        let now = real + us(100);
        assert!(!queue_pictures(&mut q, now, us(18_700), 1, Some(real)));
        assert_eq!(anchor_shift(q.front(), now, us(8350)), Duration::ZERO);
        assert!(take_due(&mut q, now).is_none());
        assert!(take_due(&mut q, real + us(9349)).is_none());
        assert!(take_due(&mut q, real + us(9350)) == Some((Shown::Generated(0), 0)));
        assert!(take_due(&mut q, real + us(18_700)) == Some((Shown::Kept, 0)));
        assert!(q.is_empty());
    }

    #[test]
    fn gpu_delay_overlaps_the_reserved_first_slot() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut q = VecDeque::new();
        assert!(!queue_pictures(&mut q, now, ms(20), 1, Some(now - ms(6))));
        assert_eq!(anchor_shift(q.front(), now, ms(3)), Duration::ZERO);
        assert_eq!(anchor_shift(q.front(), now, ms(7)), ms(3));
        q.clear();
        assert!(queue_pictures(&mut q, now, ms(20), 1, None));
        assert_eq!(anchor_shift(q.front(), now, ms(7)), ms(7));
    }

    #[test]
    fn catch_up_and_on_time_batches_keep_order_at_every_multiplier() {
        let now = Instant::now();
        let interval = Duration::from_millis(30);
        for each in 1..=5 {
            let step = interval / (each + 1);
            for kept in [None, Some(now - step), Some(now)] {
                let mut q = VecDeque::new();
                let immediate = queue_pictures(&mut q, now, interval, each, kept);
                assert_eq!(immediate, kept != Some(now));
                for k in u32::from(immediate)..each {
                    let due = now + step * (k + u32::from(!immediate));
                    assert!(take_due(&mut q, due) == Some((Shown::Generated(k as usize), 0)));
                }
                assert!(take_due(&mut q, now + interval) == Some((Shown::Kept, 0)));
                assert!(q.is_empty());
            }
            let mut q = VecDeque::new();
            assert!(!queue_pictures(&mut q, now, interval, each, Some(now)));
            assert!(take_due(&mut q, now + interval) == Some((Shown::Kept, u64::from(each))));
        }
    }

    #[test]
    fn clamp_step_bounds_low_fps_and_spikes() {
        assert_eq!(clamp_step(Duration::from_millis(1)), Duration::from_millis(4));
        assert_eq!(clamp_step(Duration::from_micros(33_333)), Duration::from_micros(33_333));
        assert_eq!(clamp_step(Duration::from_micros(66_667)), Duration::from_micros(66_667));
        assert_eq!(clamp_step(Duration::from_millis(120)), Duration::from_millis(120));
        assert_eq!(clamp_step(Duration::from_millis(250)), Duration::from_millis(160));
    }

    #[test]
    fn pacer_wait_plan_never_spins_when_disallowed_and_slot_wait_skips_completed() {
        use super::{pacer_wait_plan, slot_wait_fence, waitable_timer_ticks};
        // Disallowed spin (anchor polling / fallback sleep) must sleep the full
        // duration even when shorter than spin_margin (500 us < 750 us).
        assert_eq!(
            pacer_wait_plan(Duration::from_micros(500), Duration::from_micros(750), false),
            (Duration::from_micros(500), false)
        );
        // Allowed spin (final present deadline) subtracts spin_margin and spins tail.
        assert_eq!(
            pacer_wait_plan(Duration::from_micros(2000), Duration::from_micros(750), true),
            (Duration::from_micros(1250), true)
        );
        assert_eq!(waitable_timer_ticks(Duration::from_micros(500)), -5_000);
        assert_eq!(waitable_timer_ticks(Duration::from_nanos(1)), -1);
        // Ping-pong picture slot skips GPU queue wait whenever prior read finished.
        assert_eq!(slot_wait_fence(0, 0), 0);
        assert_eq!(slot_wait_fence(5, 5), 0);
        assert_eq!(slot_wait_fence(5, 8), 0);
        assert_eq!(slot_wait_fence(6, 5), 6);
    }

    #[test]
    fn anchor_wait_cap_keeps_kept_before_next_present() {
        // 15 FPS (~66.7 ms), 30 FPS (~33.3 ms), 60 FPS (~16.7 ms), and clamped 160 ms.
        for interval in [
            Duration::from_micros(16_667),
            Duration::from_micros(33_333),
            Duration::from_micros(66_667),
            Duration::from_millis(160),
        ] {
            for each in 1..=3 {
                let step = interval / (each + 1);
                let cap = anchor_wait_cap(interval, each);
                let kept_at = step * each + cap;
                assert!(
                    kept_at < interval,
                    "each={each} interval={interval:?}: kept_at={kept_at:?} must stay < interval"
                );
                assert!(cap > Duration::ZERO, "each={each} interval={interval:?}: cap must be positive");
            }
        }
        // Verify concrete 2x caps at 15 FPS and 30 FPS (slot - 1 ms margin).
        assert_eq!(anchor_wait_cap(Duration::from_millis(66), 1), Duration::from_millis(32));
        assert_eq!(anchor_wait_cap(Duration::from_millis(34), 1), Duration::from_millis(16));
        // At 4x (each=3), cap stays below 1/4 interval so 4x never overflows the next present.
        assert_eq!(anchor_wait_cap(Duration::from_millis(64), 3), Duration::from_millis(15));
    }
}

#[cfg(test)]
#[test]
fn ema_75_25_damps_single_frame_spike_and_settles_quickly() {
    let steady = Duration::from_micros(33_300);
    let spike = Duration::from_millis(90);
    let after_spike = smooth_interval(steady, spike);
    // (33.3 * 3 + 90) / 4 = 47.475 ms (vs 61.65 ms under 50/50 EMA)
    assert!(
        after_spike >= Duration::from_micros(47_400) && after_spike <= Duration::from_micros(47_600),
        "expected ~47.475 ms, got {after_spike:?}"
    );
    let mut cur = after_spike;
    for _ in 0..8 {
        cur = smooth_interval(cur, steady);
    }
    let delta = cur.abs_diff(steady);
    assert!(
        delta < Duration::from_millis(2),
        "75/25 EMA must decay smoothly back toward steady interval (got {cur:?})"
    );
}

#[cfg(test)]
#[test]
fn fg_spin_us_parses_default_and_clamps_range() {
    assert_eq!(parse_fg_spin_us(None), 750);
    assert_eq!(parse_fg_spin_us(Some("")), 750);
    assert_eq!(parse_fg_spin_us(Some("bad")), 750);
    assert_eq!(parse_fg_spin_us(Some("0")), 0);
    assert_eq!(parse_fg_spin_us(Some("1200")), 1200);
    assert_eq!(parse_fg_spin_us(Some("3000")), 3000);
    assert_eq!(parse_fg_spin_us(Some("9999")), 3000);
}

/// Streamline `mvecScale` from FidelityFX pixel-space motion-vector scale and
/// motion-vector dimensions: matches `skodar.rs` by returning `1.0` (rather than
/// `1.0 / vectors_size[i]`) when `vectors_scale[i] == 0.0`.
fn streamline_mvec_scale(vectors_scale: [f32; 2], vectors_size: [u32; 2]) -> [f32; 2] {
    [0, 1].map(|i| {
        if vectors_scale[i] == 0.0 {
            1.0
        } else {
            vectors_scale[i] / vectors_size[i].max(1) as f32
        }
    })
}

#[cfg(test)]
#[test]
fn streamline_mvec_scale_returns_one_when_vectors_scale_is_zero() {
    assert_eq!(streamline_mvec_scale([0.0, 0.0], [2560, 1440]), [1.0, 1.0]);
    assert_eq!(streamline_mvec_scale([0.0, -720.0], [1920, 1080]), [1.0, -720.0 / 1080.0]);
    assert_eq!(streamline_mvec_scale([1920.0, 1080.0], [1920, 1080]), [1.0, 1.0]);
    assert_eq!(streamline_mvec_scale([0.0, 0.0], [0, 0]), [1.0, 1.0]);
}


#[cfg(test)]
#[test]
fn streamline_clears_earlier_view_on_missed_present_and_resets_across_gap() {
    let view_a = View::projection_only([0.1, 100.0], 1.0, [1920, 1080], false).unwrap();
    let view_b = View::projection_only([0.1, 200.0], 1.1, [1920, 1080], false).unwrap();
    let submitted: Mutex<Option<Option<bool>>> = Mutex::new(Some(None));
    let earlier: Mutex<Option<(View, bool)>> = Mutex::new(Some((view_a, true)));

    // Consuming an explicit missed-upscale marker clears SL_EARLIER so the next
    // frame cannot interpolate across the two-frame gap with reset = false.
    assert_eq!(take_streamline_submitted(&submitted, &earlier), None);
    assert!(earlier.lock().unwrap().is_none());

    *submitted.lock().unwrap() = Some(Some(false));
    let reset_in = take_streamline_submitted(&submitted, &earlier).unwrap();
    let prev = step_streamline_earlier(&mut earlier.lock().unwrap(), view_b, true, reset_in);
    assert!(prev.is_none());
    assert!(reset_in || prev.is_none());

    // A carried reset (e.g. miss + recovery before present) also suppresses
    // pairing against the pre-gap view even while SL_EARLIER is populated.
    let prev_after_reset = step_streamline_earlier(&mut earlier.lock().unwrap(), view_a, true, true);
    assert!(prev_after_reset.is_none());

    // Normal consecutive frame preserves the prior view.
    let prev_normal = step_streamline_earlier(&mut earlier.lock().unwrap(), view_b, true, false);
    assert!(prev_normal.is_some());
}
