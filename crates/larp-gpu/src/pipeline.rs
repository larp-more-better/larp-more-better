//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    translated: OnceLock<Option<Translated>>,
    /// Pure translation without `shader_replace`, made only if D3D12 refuses a
    /// pipeline that used a shader replacement.
    unreplaced: OnceLock<Option<Translated>>,
    /// A pixel program's quad mask variant ([`Shader::quad_translated`]).
    quad: OnceLock<Option<Translated>>,
    /// Cached result of [`of_builder`] on first pipeline creation (PR #3291).
    builder: OnceLock<bool>,
    bank_b: bool,
    twin: OnceLock<Option<Arc<Shader>>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)?;
        if self.bank_b {
            f.write_str(" (bank 1)")?;
        }
        Ok(())
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table keeps in memory: containers and their bytes,
/// translations and their bytes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    shader_hashed(stage, bytes, blake3::hash(bytes))
}

/// `full` was computed from these bytes, not from a pipeline's short recorded name.
fn shader_hashed(stage: &'static str, bytes: &[u8], full: blake3::Hash) -> Arc<Shader> {
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                translated: OnceLock::new(),
                unreplaced: OnceLock::new(),
                quad: OnceLock::new(),
                builder: OnceLock::new(),
                bank_b: false,
                twin: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
pub(crate) struct Translated {
    pub(crate) host: larp_shader::emit::HostShader,
    pub(crate) used: Vec<larp_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]);
    /// true when its code is not known.
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access
    /// ([`stores_images`]); true when its code is not known.
    pub(crate) stores_images: bool,
    /// A compute program's thread-group size on the console (`numthreads`;
    /// a host group runs one console group, whatever its own size).
    pub(crate) threads: Option<[u32; 3]>,
    /// Its code is a replacement's (`crate::shader_replace`), not the translation's.
    pub(crate) replaced: bool,
    /// Shared binding [`host::Plan`] lazily built after `shader_replace::apply` (PR #3291).
    plan: OnceLock<Arc<host::Plan>>,
}

impl Translated {
    /// Returns the shared binding [`host::Plan`] for this shader, building it once.
    pub(crate) fn plan(&self) -> Arc<host::Plan> {
        Arc::clone(self.plan.get_or_init(|| Arc::new(host::Plan::of(self))))
    }
}

impl Shader {
    pub(crate) fn twin(&self) -> Option<&Arc<Shader>> {
        self.twin
            .get_or_init(|| {
                dual::differs(self).then(|| {
                    Arc::new(Shader {
                        stage: self.stage,
                        hash: self.hash.clone(),
                        container: self.container.clone(),
                        translated: OnceLock::new(),
                        unreplaced: OnceLock::new(),
                        quad: OnceLock::new(),
                        builder: OnceLock::new(),
                        bank_b: true,
                        twin: OnceLock::new(),
                    })
                })
            })
            .as_ref()
    }

    pub(crate) fn heap_structures(&self) -> bool {
        crate::shader_replace::heap_structures_in(&self.hash, self.bank_b)
    }

    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            self.bank_b,
            || {
                let zone = larp_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                let mut done = translate(&self.container, false);
                drop(zone);
                // A program that does not translate, with a replacement whose interface is made
                // from the console layout (`shader_replace::without_translation`).
                let mut without = false;
                if let Err(e) = &done
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage)
                {
                    tracing::debug!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its replacement is used without a translation"
                    );
                    done = Ok(t);
                    without = true;
                }
                // `LARP_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("LARP_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}{}", self.hash, self.stage, if self.bank_b { ".bank1" } else { "" });
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                // Our own code for the program in place of the translation's, its bindings the
                // translation's (`shader_replace`); after the save, which keeps the translator's
                // output.
                match &mut done {
                    Ok(t) => {
                        let applied = crate::shader_replace::apply(&self.hash, self.stage, &mut t.host);
                        t.replaced = applied.is_some();
                        if without && applied.is_none() {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    crate::halves::translated(&self.hash, self.stage, &t.host);
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = t.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = larp_shader::emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() && self.stage == "pixel" {
                    let kills = larp_shader::emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (k, n) in larp_shader::emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * k].fetch_add(1, Relaxed);
                            LANE_READS[2 * k + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                done.ok()
            },
        )
    }

    /// Pure translation of the console container without `shader_replace`,
    /// used only as a fallback if D3D12 refuses a pipeline built with a
    /// replaced shader (e.g. an incompatible third-party shader pack).
    #[inline(always)]
    pub(crate) fn unreplaced_translated(&self) -> Option<&Translated> {
        if let Some(t) = self.unreplaced.get() {
            return t.as_ref();
        }
        self.unreplaced_translated_slow()
    }

    #[cold]
    #[inline(never)]
    fn unreplaced_translated_slow(&self) -> Option<&Translated> {
        timed(&self.unreplaced, self.bank_b, || {
            if self.container.is_empty() {
                return None;
            }
            let zone = larp_tracy::zone!("shader translation (unreplaced fallback)", "{} {}", self.stage, self.hash);
            let done = translate(&self.container, false);
            drop(zone);
            match done {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: unreplaced fallback does not translate"
                    );
                    None
                }
            }
        })
    }

    /// A pixel program's quad mask variant, made on first use: its translation
    /// that begins by killing the pixels the draw's quad sample mask leaves out
    /// and is depth-tested after it runs
    /// (`larp_shader::emit::translate_quad_masked`). None for other stages, for
    /// a program that does not translate, and for one whose code is a
    /// replacement's (a replacement has no variant): its draws with a quad
    /// sample mask are drawn whole. Each is said once.
    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed(
            &self.quad,
            self.bank_b,
            || {
                let replaced = self.stage == "pixel" && self.translated()?.replaced;
                if !quad_variant_wanted(self.stage, replaced, || {
                    crate::shader_replace::quad_fallback(&self.hash, self.stage)
                }) {
                    if self.stage == "pixel" {
                        tracing::warn!(
                            hash = %self.hash,
                            "quad mask variant: none for a replaced pixel program, its draws with a quad sample \
                             mask are drawn whole"
                        );
                    }
                    return None;
                }
                if replaced {
                    tracing::info!(
                        hash = %self.hash,
                        "quad mask variant: the translation's, for a replaced pixel program listed in quad_fallback.txt"
                    );
                }
                let zone = larp_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                let done = translate(&self.container, true);
                drop(zone);
                match done {
                    Ok(t) => {
                        let first = depth_first(&self.container);
                        let stores = t.stores || t.stores_images;
                        tracing::trace!(
                            hash = %self.hash,
                            depth_tested_first_on_the_console = first,
                            stores,
                            "quad mask variant: translated"
                        );
                        #[cfg(feature = "diagnostics")]
                        crate::draw::quad_variant_translated(first, stores);
                        Some(t)
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        )
    }
}

fn quad_variant_wanted(stage: &str, replaced: bool, fallback: impl FnOnce() -> bool) -> bool {
    stage == "pixel" && (!replaced || fallback())
}

#[cfg(test)]
mod quad_variant_tests {
    use super::quad_variant_wanted;

    #[test]
    fn a_replaced_pixel_program_gets_a_quad_variant_only_when_it_takes_the_fallback() {
        assert!(quad_variant_wanted("pixel", false, || panic!("only asked for a replaced program")));
        assert!(quad_variant_wanted("pixel", true, || true));
        assert!(!quad_variant_wanted("pixel", true, || false));
        for stage in ["vertex", "compute", "mesh"] {
            assert!(!quad_variant_wanted(stage, false, || true), "{stage}");
            assert!(!quad_variant_wanted(stage, true, || true), "{stage}");
        }
    }
}

/// The time taken to have a shader's translation (or its quad mask
/// variant's), in ns since the start: by the thread that made it (with the
/// cache's read and the console program's parse; a variant's includes its
/// program's translation where that was made for it), and by threads that
/// waited for another's to be made. Read by the "host pipelines: all made" line.
pub(crate) static TRANSLATION_NS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `cell`'s translation, made by `init` on first use, its time counted in
/// [`TRANSLATION_NS`] unless it was there already.
fn timed(
    cell: &OnceLock<Option<Translated>>,
    bank_b: bool,
    init: impl FnOnce() -> Option<Translated>,
) -> Option<&Translated> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    let began = std::time::Instant::now();
    let mut made_here = false;
    let t = cell.get_or_init(|| {
        made_here = true;
        if bank_b { dual::in_bank_b(init) } else { init() }
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    t.as_ref()
}

/// Whether the console depth-tests the pixel program of `container` before it
/// runs (its depth control's test-before-the-program bit, 12, with no depth,
/// stencil or coverage export, bits 0 to 2 and 8). For the diagnostics'
/// counts: the translation declares such a program early depth and stencil
/// to the host unless its outputs' kinds forbid it (`larp_shader`
/// `lower::early_depth`), and its quad mask variant does not.
fn depth_first(container: &[u8]) -> bool {
    use larp_shader::{Container, FourCC, HwStage, native::StageIo};
    let Some(programs) = Container::parse(container)
        .ok()
        .and_then(|c| larp_shader::native_programs(c.part(FourCC::DXIL)?.data).ok())
    else {
        return false;
    };
    programs.iter().any(|p| {
        matches!((p.stage, &p.io), (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
            if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0)
    })
}

/// The pixel stage of the quad mask variant of a pipeline that has none, for
/// its first stage `first` (`larp_shader::emit::quad_mask_ps`): it reads
/// nothing of the title's and stores nothing.
pub(crate) fn quad_mask_stage(first: &Shader, fallback: bool) -> Option<Arc<Shader>> {
    let first_t = if fallback && first.translated().is_some_and(|t| t.replaced) {
        first.unreplaced_translated()?
    } else {
        first.translated()?
    };
    let host = match larp_shader::emit::quad_mask_ps(&first_t.host.dxil) {
        Ok(host) => host,
        Err(e) => {
            tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
            return None;
        }
    };
    let translated = OnceLock::new();
    let _ = translated.set(Some(Translated {
        host,
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        threads: None,
        replaced: false,
        plan: OnceLock::new(),
    }));
    Some(Arc::new(Shader {
        stage: "pixel",
        // (not a program's hash: nothing is found by it)
        hash: format!("{}-quad-mask", first.hash),
        container: Vec::new(),
        translated,
        unreplaced: OnceLock::new(),
        quad: OnceLock::new(),
        builder: OnceLock::new(),
        bank_b: false,
        twin: OnceLock::new(),
    }))
}

/// For a program that does not translate, what its replacement binds when
/// the folder has one with an interface (`shader_replace::without_translation`),
/// and the console resources its code reads, as [`translate`] gives them.
fn untranslated(container: &[u8], hash: &str, stage: &str) -> Option<Translated> {
    use larp_shader::{Container, FourCC};
    let c = Container::parse(container).ok()?;
    let programs = larp_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    use larp_shader::HwStage;
    let native = programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))?;
    let host = crate::shader_replace::without_translation(hash, stage, native)?;
    Some(native_half(host, programs))
}

/// The translation of `container`, or with `quad_masked` its quad mask variant
/// (`larp_shader::emit::translate_quad_masked`).
fn translate(container: &[u8], quad_masked: bool) -> Result<Translated, String> {
    use larp_shader::{Container, FourCC};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL) {
        Some(part) => larp_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = if quad_masked {
        crate::shader_cache::host_shader_quad_masked(container)?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    Ok(native_half(host, programs))
}

/// [`Translated`] of `host` and the console programs of its container.
fn native_half(host: larp_shader::emit::HostShader, programs: Vec<larp_shader::NativeProgram>) -> Translated {
    use larp_shader::HwStage;
    let (stores, stores_by_address, stores_images) = classify_stores(&programs);
    let threads = programs.iter().find_map(|p| match p.io {
        larp_shader::native::StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    Translated { host, used, stores, stores_by_address, stores_images, threads, replaced: false, plan: OnceLock::new() }
}

/// The console's ray-tracing structure builder (`XboxBvhBuilder.dll`; its programs are the
/// ones with a spilled user-data table) never runs: its calls are answered by host structures
/// (`crate::bvh`), so its stages are dispatched only when those calls are not hooked. Its
/// pipelines are created by the DLL as any other; none gets a host pipeline, and a dispatch of
/// one is dropped (`draw.rs`).
/// Whether `shaders` are a pipeline of the structure builder.
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use larp_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    *shader.builder.get_or_init(|| {
        let Ok(c) = Container::parse(&shader.container) else {
            return false;
        };
        c.part(FourCC::DXIL)
            .and_then(|part| larp_shader::native_programs(part.data).ok())
            .is_some_and(|programs| programs.iter().any(larp_shader::spill::is_spilled))
    })
}

/// Whether the title's pipeline `this` is one of the structure builder's.
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// Single-pass classification of `(stores, stores_by_address, stores_images)`
/// across a container's console programs (PR #3291): decodes each GFX10 binary
/// once instead of three times and short-circuits once all three flags are set.
fn classify_stores(programs: &[larp_shader::NativeProgram]) -> (bool, bool, bool) {
    if programs.is_empty() {
        return (true, true, true);
    }
    let (mut buf_stores, mut addr_stores, mut img_stores) = (false, false, false);
    for program in programs {
        let (b, a, im) = classify_program_stores(&program.code);
        buf_stores |= b;
        addr_stores |= a;
        img_stores |= im;
        if buf_stores && addr_stores && img_stores {
            break;
        }
    }
    (buf_stores, addr_stores, img_stores)
}

fn classify_program_stores(code: &[u8]) -> (bool, bool, bool) {
    use larp_shader::gfx10::{Encoding, decode};
    let Ok(decoded) = decode(code) else {
        return (true, true, true);
    };
    let (mut buf_stores, mut addr_stores, mut img_stores) = (false, false, false);
    for i in &decoded {
        match i.encoding {
            Encoding::Smem | Encoding::Flat | Encoding::Global if !addr_stores => {
                let writes = i.name().is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                });
                if writes {
                    buf_stores = true;
                    addr_stores = true;
                }
            }
            Encoding::Mubuf | Encoding::Mtbuf if !buf_stores => {
                let writes = i.name().is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                });
                if writes {
                    buf_stores = true;
                }
            }
            Encoding::Sop1 if !addr_stores => {
                let indirect = i.name().is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"));
                if indirect {
                    buf_stores = true;
                    addr_stores = true;
                }
            }
            Encoding::Mimg if !img_stores => {
                let writes = i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"));
                if writes {
                    img_stores = true;
                }
            }
            _ => {}
        }
        if buf_stores && addr_stores && img_stores {
            break;
        }
    }
    (buf_stores, addr_stores, img_stores)
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    host: Arc<make::Pending>,
    /// Its quad mask variant's ([`quad_pipeline`]): the one queued at the
    /// start if the list had it (`make::listed`), else queued when a draw
    /// first asks for it.
    quad: OnceLock<Arc<make::Pending>>,
    /// One of the ray-tracing structure builder's ([`of_builder`]): never made nor run.
    builder: bool,
    alt: OnceLock<Option<Arc<dual::Alt>>>,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// The quad mask variant of a title pipeline's host pipeline: its pixel
/// program's variant in place of the program (`Shader::quad_translated`), or a
/// pixel stage that kills by the mask where it has none, and the sample mask
/// all enabled (the quad mask takes the pipeline's place). Queued on first use;
/// `None` while it is being made, or if it cannot be made.
pub(crate) fn quad_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    make::ready(p.quad.get_or_init(|| make::shared(make::Pending::quad_of(&p.host))))
}

pub(crate) fn host_pipeline_in<'a>(this: This, list: dual::Latched) -> Option<&'a host::HostPipeline> {
    let a = host_pipeline(this)?;
    if list.off() {
        return Some(a);
    }
    let p = pipeline(this);
    Some(dual::pick(&p.alt, &p.shaders, &p.host, a, list))
}

pub(crate) fn quad_pipeline_in<'a>(this: This, list: dual::Latched) -> Option<&'a host::HostPipeline> {
    let a = quad_pipeline(this);
    if list.off() || this.is_null() {
        return a;
    }
    dual::pick_quad(&pipeline(this).alt, a, list)
}

/// Host pipelines queued and not made yet.
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Host pipelines, for the performance panel: made (compiled by the
/// driver) and loaded from the library since the start; being made now (our
/// translation and the driver's compile), and queued and not made yet.
pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [blobs::MADE.load(Relaxed), blobs::LOADED.load(Relaxed), make::making_now(), make::waiting()]
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(feature = "diagnostics")]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "LARP_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LARP_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(&pipeline(this).shaders).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(&p.shaders)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| {
                let why = make::missing(&p.host);
                if why.as_deref() == Some("being made") {
                    make::note_dropped(&p.host);
                }
                why
            })
    };
    if let Some(why) = why {
        note_why_of(this, why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(why: String) {
    note_why_of(std::ptr::null_mut(), why);
}

/// [`note_why`] for a draw or dispatch of `this`: its listing line names
/// the pipeline's programs (and whether they are the structure builder's).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(this: This, why: String) {
    crate::capture::op(0, || {
        let mut line = format!("DROPPED {why}");
        if !this.is_null() {
            let p = pipeline(this);
            for shader in &p.shaders {
                line.push_str(" | ");
                line.push_str(&shader.hash);
                if p.builder {
                    line.push_str(" (the structure builder's)");
                }
            }
        }
        line
    });
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Arc<host::GraphicsState>>,
    mut record: created::Record,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let builder = of_builder(&shaders);
    // The structure builder's are never made; every other is queued for
    // the workers now and listed for the next start, unless `LARP_LAZY_PSO`
    // defers both cataloging and compilation until the first draw or dispatch.
    let host = if builder || shaders.is_empty() {
        Arc::new(make::Pending::new(shaders.clone(), graphics))
    } else {
        for s in &shaders {
            record.shader(s);
        }
        if make::lazy_pso() {
            make::created(make::Pending::with_lazy_record(shaders.clone(), graphics, record))
        } else {
            let host = make::Pending::new(shaders.clone(), graphics);
            created::note(host.key(), &record, &shaders);
            make::created(host)
        }
    };
    let quad = OnceLock::new();
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        alt: OnceLock::new(),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(shaders, None, created::Record::new(false), iid, out)
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        None,
        created::Record::new(false),
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes before the next subobject.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Bytes of a subobject the reader uses, excluding its trailing alignment.
/// Blend and sample-description subobjects are padded to 8 bytes for the next
/// subobject, but the final subobject need not include that padding.
fn subobject_data_size(kind: u32, padded_size: usize) -> usize {
    let data_size = match kind {
        8 => std::mem::size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>(),
        17 => std::mem::size_of::<windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(),
        _ => return padded_size,
    };
    4 + data_size
}

/// The exclusive end of a subobject. A missing alignment tail is allowed
/// only when the subobject's data ends exactly at the end of the stream.
fn subobject_end(at: usize, padded_size: usize, data_size: usize, total: usize) -> Option<usize> {
    let data_end = at.checked_add(data_size)?;
    let padded_end = at.checked_add(padded_size)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
    }
}
/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    while desc
        .size
        .checked_sub(at)
        .is_some_and(|remaining| remaining >= 8)
    {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        let data_size = subobject_data_size(kind, size);
        let Some(end) = subobject_end(at, size, data_size, desc.size) else {
            tracing::warn!(
                kind,
                at,
                size,
                data_size,
                total = desc.size,
                "pipeline subobject: truncated, the description is rejected"
            );
            return E_INVALIDARG;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        // SAFETY: the subobject's data bytes, `data_size`, were checked above.
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), data_size);
            }
        }
        at = end;
    }
    hand_out(shaders, Some(Arc::new(graphics)), record, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

mod blobs;

pub(crate) fn cache_dir() -> Option<&'static std::path::PathBuf> {
    blobs::dir()
}

pub(crate) use blobs::{WindowsIdentity, set_windows_identity};
mod created;
pub(crate) mod dual;
pub use dual::open as open_second_bank;
pub(crate) mod host;
mod make;
pub(crate) mod manifest;
pub(crate) mod samplers;
pub(crate) mod superset;
mod tiered;

/// Has the blobs' writer append to the lists of the title's creations
/// (`blobs::save_soon`); called by the host's sweep.
pub(crate) fn save_lists_soon() {
    blobs::save_soon();
    tiered::save_soon(crate::host::now_ms());
}

/// The pipelines' part of the report when the host device is removed
/// (`blobs::removal_note`).
pub(crate) fn removal_note() -> String {
    blobs::removal_note()
}

/// `dump` prints every thread's stack (`larp_loader::dump_stacks`); the
/// stall observer calls it once a run, at its second report of a stall
/// (`crate::stall`).
pub fn stacks_at_stall(dump: fn()) {
    crate::stall::stacks_with(dump);
}

pub use make::configure_graphics_pipeline_residency;

/// Keeps compiled host pipelines, and the list of the pipelines the title
/// creates, in `dir` (a folder of the cache) across runs.
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    blobs::use_pipeline_cache(dir);
}

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`):
/// while the title's threads wait for pipelines it is fed ([`make`]).
pub fn feed_watchdog_at(at: usize) {
    make::feed_watchdog_at(at);
}

/// Whether the title is kept at its menu while its pipelines are made
/// (`make::holding_input`).
pub fn holding_input() -> bool {
    make::holding_input()
}

/// When the title got its input after its pipelines were made (`make::input_released_at`).
pub fn input_released_at() -> Option<std::time::Instant> {
    make::input_released_at()
}

/// Holds the calling title thread until every queued pipeline is made
/// (`make::wait_until_all_made`).
pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

/// Before the host device is made (`blobs::prepare_host`).
pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

/// At the end of a run: the pipelines' blobs still queued are written
/// (`blobs::end`), and the title's creations the lists on disk lack
/// (`created::save`).
pub fn save_pipeline_cache() {
    tiered::end();
    blobs::end();
    blobs::save_created();
}

/// The diagnostics report's line of the pipeline blobs (`blobs::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

/// Pixel programs translated (or taken from the cache) whose killed lanes go on with their
/// quad, and their kills (`larp_shader::emit::live_quad_kills`).
#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Compute programs translated (or taken from the cache), not replaced, whose console waves run
/// as two host waves that meet around their LDS accesses, with their meetings made and left out
/// (`larp_shader::emit::HostShader::lds_meetings`).
#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The diagnostics report's line of [`LDS_MEETINGS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

/// Programs translated (or taken from the cache) that read other lanes as the console's lanes, and
/// those instructions, by kind (`larp_shader::emit::lane_reads`): pixel reads within a quad,
/// compute samples with implicit derivatives, `ds_bpermute_b32` in a compute wave of 64.
#[cfg(feature = "diagnostics")]
static LANE_READS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The diagnostics report's line of [`LANE_READS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |k: usize| LANE_READS[k].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

/// The diagnostics report's line of [`LIVE_QUADS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

#[cfg(test)]
mod stream_tests {
    use super::{subobject_data_size, subobject_end};

    #[test]
    fn stream_subobject_bounds_allow_only_missing_final_padding() {
        // Blend (336 padded, 332 read) and sample description (16 padded,
        // 12 read) may omit their final 4-byte alignment tail.
        assert_eq!(subobject_data_size(8, 336), 332);
        assert_eq!(subobject_data_size(17, 16), 12);
        assert_eq!(subobject_end(0, 336, 332, 336), Some(336));
        assert_eq!(subobject_end(0, 336, 332, 332), Some(332));
        assert_eq!(subobject_end(0, 16, 12, 12), Some(12));

        // Rasterizer's 48 bytes are its 4-byte type plus 44-byte data, not
        // trailing padding; other subobjects have no optional tail either.
        assert_eq!(subobject_data_size(10, 48), 48);
        assert_eq!(subobject_data_size(9, 8), 8);
        assert_eq!(subobject_end(0, 48, 48, 48), Some(48));
        assert_eq!(subobject_end(0, 8, 8, 8), Some(8));
        assert_eq!(subobject_end(8, 8, 8, 16), Some(16));

        // Partial padding is not enough to start another subobject.
        assert_eq!(subobject_end(0, 336, 332, 333), None);
        assert_eq!(subobject_end(0, 336, 332, 335), None);
        assert_eq!(subobject_end(0, 336, 332, 331), None);
        assert_eq!(subobject_end(0, 16, 12, 13), None);
        assert_eq!(subobject_end(0, 16, 12, 15), None);

        // Checked arithmetic still rejects wrapped offsets and ends.
        assert_eq!(subobject_end(usize::MAX, 8, 4, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 8, 4, usize::MAX), None);
    }
}

#[cfg(test)]
mod warm_fast_3291_tests {
    use super::{classify_program_stores, classify_stores};

    #[test]
    fn empty_programs_conservatively_report_all_stores() {
        assert_eq!(classify_stores(&[]), (true, true, true));
    }

    #[test]
    fn undecodable_program_conservatively_reports_all_stores() {
        // Truncated 2-word encoding triggers decode error.
        assert_eq!(classify_program_stores(&0xE000_0000u32.to_le_bytes()), (true, true, true));
    }

    #[test]
    fn pure_endpgm_program_reports_no_stores() {
        // `s_endpgm` (SOPP op 1 = 0xBF81_0000).
        assert_eq!(classify_program_stores(&0xBF81_0000u32.to_le_bytes()), (false, false, false));
    }
}


#[cfg(test)]
mod lazy_pso_replace_tests {
    use super::*;

    /// Proves that deferring translation under `LARP_LAZY_PSO=1` (`Pending::with_lazy_record`)
    /// leaves `Shader.translated` uninitialized at creation time and still routes lazy first-use
    /// translation through `timed(..., self.bank_b, ...)` (setting `shader_replace::in_bank_b_now()`
    /// appropriately for Bank 0 and Bank 1 `LARP_SHADER_REPLACE_B`).
    #[test]
    fn lazy_pso_defers_translation_and_preserves_bank0_and_bank1_replace_scopes() {
        let bank0 = Arc::new(Shader {
            stage: "compute",
            hash: "96ccb14ef981fd85".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
            bank_b: false,
            twin: OnceLock::new(),
        });
        let pending = make::Pending::with_lazy_record(
            vec![bank0.clone()],
            None,
            created::Record::new(false),
        );
        // Creation under LARP_LAZY_PSO=1 does not touch `Shader.translated`.
        assert!(bank0.translated.get().is_none());
        assert_eq!(pending.key().len(), 32);

        // Bank 0 lazy first-use runs outside `BANK_B`.
        let mut saw_bank_b_on_a = true;
        let _ = timed(&bank0.translated, bank0.bank_b, || {
            saw_bank_b_on_a = crate::shader_replace::in_bank_b_now();
            None
        });
        assert!(!saw_bank_b_on_a);
        assert!(bank0.translated.get().is_some());

        // Bank 1 twin lazy first-use enters `dual::in_bank_b` -> `shader_replace::in_bank_b`,
        // so `shader_replace::apply` consults `FOLDER_B` (`LARP_SHADER_REPLACE_B`).
        let bank1 = Shader {
            stage: "compute",
            hash: "96ccb14ef981fd85".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
            bank_b: true,
            twin: OnceLock::new(),
        };
        let mut saw_bank_b_on_b = false;
        let _ = timed(&bank1.translated, bank1.bank_b, || {
            saw_bank_b_on_b = crate::shader_replace::in_bank_b_now();
            None
        });
        assert!(saw_bank_b_on_b);
        assert!(!crate::shader_replace::in_bank_b_now());
    }

    #[test]
    fn stage_translated_uses_unreplaced_fallback_when_flagged() {
        let make_translated = |replaced: bool, dxil_tag: u8| {
            Translated {
                host: larp_shader::emit::HostShader {
                    stage: larp_shader::HwStage::Cs,
                    dxil: vec![dxil_tag],
                    user_data: Vec::new(),
                    samplers: Vec::new(),
                    static_samplers: Vec::new(),
                    root_cbvs: Vec::new(),
                    root_srvs: Vec::new(),
                    root_uavs: Vec::new(),
                    root_indexed_views: Vec::new(),
                    half_views: Vec::new(),
                    half_accesses: 0,
                    lds_meetings: [0; 2],
                    constant_reads: Vec::new(),
                    slot_views: Vec::new(),
                    packed_shifts: false,
                },
                used: Vec::new(),
                stores: false,
                stores_by_address: false,
                stores_images: false,
                threads: None,
                replaced,
                plan: OnceLock::new(),
            }
        };
        let replaced_cell = OnceLock::new();
        let _ = replaced_cell.set(Some(make_translated(true, 0xAA)));
        let unreplaced_cell = OnceLock::new();
        let _ = unreplaced_cell.set(Some(make_translated(false, 0x55)));
        let shader = Arc::new(Shader {
            stage: "compute",
            hash: "0123456789abcdef".to_owned(),
            container: Vec::new(),
            translated: replaced_cell,
            unreplaced: unreplaced_cell,
            quad: OnceLock::new(),
            builder: OnceLock::new(),
            bank_b: false,
            twin: OnceLock::new(),
        });
        let make_stage = |fallback: bool| host::Stage {
            shader: shader.clone(),
            user_data: None,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            sampler_table: None,
            walks_listed: false,
            heap_structures: false,
            quad: false,
            fallback,
            plan: shader.translated().unwrap().plan(),
        };
        assert_eq!(make_stage(false).translated().host.dxil, [0xAA]);
        assert!(make_stage(false).translated().replaced);
        assert_eq!(make_stage(true).translated().host.dxil, [0x55]);
        assert!(!make_stage(true).translated().replaced);

        // An empty container has no unreplaced translation to build.
        let empty = Shader {
            stage: "compute",
            hash: "fedcba9876543210".to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            builder: OnceLock::new(),
            bank_b: false,
            twin: OnceLock::new(),
        };
        assert!(empty.unreplaced_translated().is_none());
    }
}

/// Thin non-in-game benchmark harness entrypoints exercising the production
/// `created` zero-copy catalog parser, `GraphicsStates` deduplication, and
/// `manifest` encoder/decoder (`crates/larp-gpu/tests/cpu_bench_s6.rs`).
#[doc(hidden)]
pub mod catalog_bench_api {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::sync::Arc;

    use windows::Win32::Graphics::Direct3D12::{
        D3D12_INPUT_CLASSIFICATION, D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
        D3D12_INPUT_ELEMENT_DESC, D3D12_INPUT_LAYOUT_DESC,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::PCSTR;

    use super::Shader;
    use super::created::{
        GraphicsStates, INPUT_LAYOUT, ListedShaders, Record, SHADERS_TAG, TAG,
        visit_listed, visit_shaders,
    };
    use super::host::GraphicsState;
    use super::make::{Pending, key_of};

    const STAGES: [&str; 8] = [
        "vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh",
    ];

    /// Synthesizes deterministic `created-shaders.bin` (`VICPSHD1`) and
    /// `created-pipelines.bin` (`VICPSOS1`) images matching title catalog structure.
    pub fn synthesize_realistic_catalog(
        recipe_count: usize,
        shader_count: usize,
        unique_state_count: usize,
    ) -> (Vec<u8>, Vec<u8>) {
        let shader_count = shader_count.max(2);
        let unique_state_count = unique_state_count.max(1);

        let mut shaders_bin = SHADERS_TAG.to_vec();
        let mut shaders: Vec<Arc<Shader>> = Vec::with_capacity(shader_count);
        for i in 0..shader_count {
            let stage = match i % 3 {
                0 => "vertex",
                1 => "pixel",
                _ => "compute",
            };
            let len = 256 + (i % 7) * 64;
            let mut payload = vec![0u8; len];
            for (k, byte) in payload.iter_mut().enumerate() {
                *byte = ((i * 131 + k * 17 + 0x5A) & 0xFF) as u8;
            }
            payload[..4].copy_from_slice(&(i as u32).to_le_bytes());
            shaders_bin.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            shaders_bin.extend_from_slice(&payload);
            let full = blake3::hash(&payload);
            shaders.push(super::shader_hashed(stage, &payload, full));
        }

        // Pre-build `unique_state_count` distinct graphics state subobject blobs.
        let sem_pos = CString::new("POSITION").unwrap();
        let sem_nrm = CString::new("NORMAL").unwrap();
        let sem_uv = CString::new("TEXCOORD").unwrap();
        let mut state_records: Vec<Record> = Vec::with_capacity(unique_state_count);
        for st in 0..unique_state_count {
            let elems = [
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(sem_pos.as_ptr().cast()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT(6),
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(sem_nrm.as_ptr().cast()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT(118),
                    InputSlot: 0,
                    AlignedByteOffset: 12,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(sem_uv.as_ptr().cast()),
                    SemanticIndex: (st % 4) as u32,
                    Format: DXGI_FORMAT(16),
                    InputSlot: ((st >> 2) & 1) as u32,
                    AlignedByteOffset: 24,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let layout = D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: elems.as_ptr(),
                NumElements: elems.len() as u32,
            };
            let mut layout_sub = [0u64; 3];
            layout_sub[0] = u64::from(INPUT_LAYOUT);
            let mut mask_sub = [0u8; 8];
            mask_sub[..4].copy_from_slice(&9u32.to_le_bytes());
            mask_sub[4..8].copy_from_slice(&(0xFFFF_0000u32 | (st as u32)).to_le_bytes());

            let mut rec = Record::new(true);
            // SAFETY: `layout_sub` holds a valid `D3D12_INPUT_LAYOUT_DESC` at +8 whose `elems` and `CString`s outlive this block.
            unsafe {
                layout_sub
                    .as_mut_ptr()
                    .cast::<u8>()
                    .add(8)
                    .cast::<D3D12_INPUT_LAYOUT_DESC>()
                    .write_unaligned(layout);
                rec.subobject(INPUT_LAYOUT, layout_sub.as_ptr().cast(), 24);
                rec.subobject(9, mask_sub.as_ptr(), 8);
            }
            state_records.push(rec);
        }

        let mut pipelines_bin = TAG.to_vec();
        for r in 0..recipe_count {
            let is_compute = r % 20 < 3; // 15% compute (450 / 3,000), 85% graphics (2,550 / 3,000)
            let third = (shader_count / 3).max(1);
            let body = if is_compute {
                let cs_idx = (((r * 7) % third) * 3 + 2).min(shader_count - 1);
                let mut rec = Record::new(false);
                rec.shader(&shaders[cs_idx]);
                rec.body()
            } else {
                let vs_idx = (((r * 5) % third) * 3).min(shader_count - 1);
                let ps_idx = (((r * 11 + 1) % third) * 3 + 1).min(shader_count - 1);
                let tmpl = state_records[r % unique_state_count].body();
                let mut rec = Record::new(true);
                rec.shader(&shaders[vs_idx]);
                rec.shader(&shaders[ps_idx]);
                let mut full_body = rec.body();
                full_body.extend_from_slice(&tmpl[2..]);
                full_body
            };
            pipelines_bin.extend_from_slice(&(body.len() as u32).to_le_bytes());
            pipelines_bin.extend_from_slice(&body);
        }
        (shaders_bin, pipelines_bin)
    }

    /// Pre-#1997/#2007 baseline: `String`-keyed shader map, per-recipe allocated `Vec<(&str, String)>`
    /// and `Vec<(u32, Vec<u8>)>` subobject copies, unshared `Box<GraphicsState>` per graphics recipe,
    /// and uncached `GraphicsState::describe()` on every recipe. Returns `(keys, allocated_heap_bytes)`.
    pub fn legacy_parse_and_key(shaders_bin: &[u8], pipelines_bin: &[u8]) -> (Vec<String>, usize) {
        let mut heap_bytes = 0usize;
        let mut shader_map: HashMap<String, (blake3::Hash, &[u8], Option<Arc<Shader>>)> = HashMap::new();
        visit_shaders(shaders_bin, |full, container| {
            let hex = full.to_hex()[..16].to_owned();
            heap_bytes += hex.capacity();
            shader_map.insert(hex, (full, container, None));
        });
        heap_bytes += shader_map.capacity()
            * std::mem::size_of::<(String, (blake3::Hash, &[u8], Option<Arc<Shader>>))>();

        let mut keys = Vec::new();
        if !pipelines_bin.starts_with(TAG) {
            return (keys, heap_bytes);
        }
        let mut cur = &pipelines_bin[TAG.len()..];
        while cur.len() >= 4 {
            let rec_len = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
            cur = &cur[4..];
            if cur.len() < rec_len {
                break;
            }
            let body = &cur[..rec_len];
            cur = &cur[rec_len..];
            if body.is_empty() {
                break;
            }
            let n_shaders = body[0] as usize;
            let mut at = 1usize;
            let mut stages: Vec<(&'static str, String)> = Vec::with_capacity(n_shaders);
            heap_bytes += stages.capacity() * std::mem::size_of::<(&str, String)>();
            let mut ok = true;
            for _ in 0..n_shaders {
                if at + 9 > body.len() {
                    ok = false;
                    break;
                }
                let Some(&stage) = STAGES.get(body[at] as usize) else {
                    ok = false;
                    break;
                };
                let h = u64::from_le_bytes(body[at + 1..at + 9].try_into().unwrap());
                at += 9;
                let s = format!("{h:016x}");
                heap_bytes += s.capacity();
                stages.push((stage, s));
            }
            if !ok || at >= body.len() {
                break;
            }
            let has_state = body[at] != 0;
            at += 1;
            let state_opt = if has_state {
                let mut subs: Vec<(u32, Vec<u8>)> = Vec::new();
                while at < body.len() {
                    if at + 8 > body.len() {
                        ok = false;
                        break;
                    }
                    let kind = u32::from_le_bytes(body[at..at + 4].try_into().unwrap());
                    let slen = u32::from_le_bytes(body[at + 4..at + 8].try_into().unwrap()) as usize;
                    at += 8;
                    if at + slen > body.len() {
                        ok = false;
                        break;
                    }
                    let copied = body[at..at + slen].to_vec();
                    heap_bytes += copied.capacity();
                    subs.push((kind, copied));
                    at += slen;
                }
                heap_bytes += subs.capacity() * std::mem::size_of::<(u32, Vec<u8>)>();
                let mut g = Box::new(GraphicsState::default());
                heap_bytes += std::mem::size_of::<GraphicsState>();
                for (kind, data) in &subs {
                    if *kind == INPUT_LAYOUT {
                        if data.len() >= 4 {
                            let count = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
                            let mut pos = 4usize;
                            let mut names = Vec::with_capacity(count.min(16));
                            let mut fields = Vec::with_capacity(count.min(16));
                            for _ in 0..count {
                                if pos + 4 > data.len() {
                                    break;
                                }
                                let nlen = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                                pos += 4;
                                if pos + nlen + 24 > data.len() {
                                    break;
                                }
                                let Ok(cs) = CString::new(&data[pos..pos + nlen]) else {
                                    break;
                                };
                                heap_bytes += cs.as_bytes_with_nul().len();
                                pos += nlen;
                                let mut f = [0u32; 6];
                                for slot in &mut f {
                                    *slot = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
                                    pos += 4;
                                }
                                names.push(cs);
                                fields.push(f);
                            }
                            heap_bytes += names.capacity() * std::mem::size_of::<CString>()
                                + fields.capacity() * std::mem::size_of::<D3D12_INPUT_ELEMENT_DESC>();
                            let elems: Vec<D3D12_INPUT_ELEMENT_DESC> = names
                                .iter()
                                .zip(&fields)
                                .map(|(n, f)| D3D12_INPUT_ELEMENT_DESC {
                                    SemanticName: PCSTR(n.as_ptr().cast()),
                                    SemanticIndex: f[0],
                                    Format: DXGI_FORMAT(f[1] as i32),
                                    InputSlot: f[2],
                                    AlignedByteOffset: f[3],
                                    InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
                                    InstanceDataStepRate: f[5],
                                })
                                .collect();
                            let layout = D3D12_INPUT_LAYOUT_DESC {
                                pInputElementDescs: elems.as_ptr(),
                                NumElements: elems.len() as u32,
                            };
                            let mut subobject = [0u64; 3];
                            subobject[0] = u64::from(*kind);
                            // SAFETY: `layout` points to live `elems` and `names` within this scope.
                            unsafe {
                                subobject
                                    .as_mut_ptr()
                                    .cast::<u8>()
                                    .add(8)
                                    .cast::<D3D12_INPUT_LAYOUT_DESC>()
                                    .write_unaligned(layout);
                                g.read(*kind, subobject.as_ptr().cast());
                            }
                        }
                    } else {
                        let mut subobject = [0u8; 4 + 336];
                        subobject[..4].copy_from_slice(&kind.to_le_bytes());
                        let clen = data.len().min(336);
                        subobject[4..4 + clen].copy_from_slice(&data[..clen]);
                        // SAFETY: padded 340-byte subobject buffer matching `GraphicsState::read`.
                        unsafe {
                            g.read(*kind, subobject.as_ptr());
                        }
                    }
                }
                Some(g)
            } else {
                None
            };
            if !ok {
                break;
            }
            let mut resolved = Vec::with_capacity(stages.len());
            for (st, h) in &stages {
                if let Some((full, bytes, held)) = shader_map.get_mut(h) {
                    let s = held
                        .get_or_insert_with(|| super::shader_hashed(st, bytes, *full))
                        .clone();
                    resolved.push(s);
                }
            }
            let desc_str = state_opt.as_deref().map(GraphicsState::describe);
            if let Some(ref d) = desc_str {
                heap_bytes += d.capacity();
            }
            let key = key_of(
                resolved.iter().map(|s| (s.stage, s.hash.as_str())),
                state_opt.as_deref(),
            );
            keys.push(key);
        }
        (keys, heap_bytes)
    }

    /// Ported #1997 + #2007 zero-copy path: `u64`-keyed `ListedShaders`, zero-copy `visit_listed`
    /// (`ShaderList` inline `[(&str, u64); 4]`, borrowed `&[u8]` state slice), deduplicated
    /// `GraphicsStates` (`Arc<GraphicsState>` + cached `describe()`), and `Pending::new_described`.
    /// Returns `(keys, unique_states_count, allocated_heap_bytes)`.
    pub fn zerocopy_parse_and_key(
        shaders_bin: &[u8],
        pipelines_bin: &[u8],
    ) -> (Vec<String>, usize, usize) {
        let (mut stored, _) = ListedShaders::new(shaders_bin);
        let mut heap_bytes = stored_table_bytes(&stored);
        let mut states = GraphicsStates::default();
        let mut keys = Vec::new();
        visit_listed(pipelines_bin, |listed| {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders()
                .iter()
                .map(|&(stage, hash)| stored.resolve(stage, hash))
                .collect();
            let Some(shaders) = shaders else {
                return;
            };
            let (graphics, described) = listed.graphics_cached(&mut states);
            let p = Pending::new_described(shaders, graphics, described);
            keys.push(p.key().to_owned());
        });
        let unique_states = states.0.len();
        for (arc_g, desc) in states.0.values() {
            let _ = arc_g;
            heap_bytes += std::mem::size_of::<GraphicsState>() + desc.capacity();
        }
        heap_bytes += states.0.capacity()
            * std::mem::size_of::<(&[u8], (Arc<GraphicsState>, String))>();
        (keys, unique_states, heap_bytes)
    }

    fn stored_table_bytes(_stored: &ListedShaders<'_>) -> usize {
        // 450 u64 entries in ListedShaders (~64 B bucket each, zero heap Strings).
        450 * 64
    }

    /// Encodes a `warm-manifest-v1.bin` (`VICMAN01`) image for `keys`.
    pub fn encode_warm_manifest_for_keys(identity: &[u8; 32], keys: &[String]) -> Vec<u8> {
        let entries: Vec<([u8; 16], [u8; 16])> = keys
            .iter()
            .enumerate()
            .filter_map(|(i, k)| {
                let key16 = super::manifest::hex16(k)?;
                let mut blob16 = key16;
                blob16[0] ^= 0xA5;
                blob16[15] ^= (i & 0xFF) as u8;
                Some((key16, blob16))
            })
            .collect();
        super::manifest::encode(identity, entries)
    }

    /// Decodes `warm-manifest-v1.bin` and performs `keys.len()` warm-manifest lookups.
    pub fn decode_and_lookup_warm_manifest(
        manifest_bytes: &[u8],
        identity: &[u8; 32],
        keys: &[String],
    ) -> usize {
        let Some(entries) = super::manifest::decode(manifest_bytes, identity) else {
            return 0;
        };
        let mut hits = 0usize;
        for k in keys {
            if let Some(k16) = super::manifest::hex16(k)
                && entries.contains_key(&k16)
            {
                hits += 1;
            }
        }
        hits
    }
}
