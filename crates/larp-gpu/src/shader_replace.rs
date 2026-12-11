//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `LARP_SHADER_REPLACE=<folder>` when that is
//! set, else the first that exists of `shader-replace` in the executable's
//! folder (a distribution's layout), then the build tree's
//! `target\shader-replace`, where the build compiles the replacements
//! ([`candidates`] lists them). The folder taken is logged, with any other set
//! that exists beside it, so a package's older shaders shadowing a local build
//! are visible instead of inferred (#2918).
//! `larp run` and `translate` stop at their start, with the folders
//! they looked for, when none is found or it cannot be read ([`open`]):
//! the programs the layer runs are those with their replacements.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The folder is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line. A refused file, or a replacement whose bindings the host does not
//! declare, leaves the translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use larp_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use larp_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
};
use larp_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// Whether the resource is a `RaytracingAccelerationStructure` (DXIL
    /// resource kind 16, in the records of `PSV0` version 1 and later; a raw
    /// SRV by its type).
    structure: bool,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A compact key for the replacement filename's 16 hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(hash: &str) -> Option<Self> {
        if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u64::from_str_radix(hash, 16).ok().map(Self)
    }
}

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    packed_shifts: bool,
    quad_fallback: bool,
    v1_table_abi: bool,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
    /// Same program and interface compiled for the 2M-slot descriptor heap.
    wide: Option<Box<File>>,
    /// Sidecar `-Od` build for drivers whose compiler OOMs on the `-O3` binary.
    od: Option<Box<File>>,
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<HashMap<(ReplacementHash, &'static str), File>, String>> =
    OnceLock::new();

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);

/// What the folder [`open`] read holds, taken just before [`read`]: its path
/// and every file of it and of its variant folders, by name and bytes
/// ([`folder_identity`]).
static READ_IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();
static READ_IDENTITY_B: OnceLock<[u8; 32]> = OnceLock::new();

/// What identifies the replacements this run uses, for the pipelines' warm
/// manifest (`pipeline::manifest`): whether they are switched off, whether
/// and why the folder was not read, and what it holds ([`READ_IDENTITY`]).
pub(crate) fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&[u8::from(switched_off())]);
    match FOLDER.get() {
        None => {
            hash.update(b"unopened");
        }
        Some(Err(why)) => {
            hash.update(b"unread");
            hash.update(why.as_bytes());
        }
        Some(Ok(_)) => {
            hash.update(b"read");
            hash.update(READ_IDENTITY.get().map_or(&[0u8; 32][..], |id| &id[..]));
        }
    }
    if let Some(id_b) = READ_IDENTITY_B.get() {
        hash.update(b"bank_b");
        hash.update(id_b);
    }
    *hash.finalize().as_bytes()
}

/// The folder's path and its files and those of its variant folders
/// ([`attach_variants`]), each by its path in the folder and its bytes, in
/// sorted order; a file that does not read counts by its error's kind.
fn folder_identity(dir: &Path) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    let mut part = |bytes: &[u8]| {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    part(dir.as_os_str().as_encoded_bytes());
    for sub in ["", "heap-2097152", "nvidia-od", "nvidia-od/heap-2097152"] {
        let at = if sub.is_empty() { dir.to_path_buf() } else { dir.join(sub) };
        let Ok(entries) = std::fs::read_dir(&at) else {
            part(format!("{sub}: none").as_bytes());
            continue;
        };
        let mut names: Vec<_> =
            entries.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name()).collect();
        names.sort();
        part(format!("{sub}: {}", names.len()).as_bytes());
        for name in names {
            part(name.as_encoded_bytes());
            match std::fs::read(at.join(&name)) {
                Ok(bytes) => part(&bytes),
                Err(e) => part(format!("unreadable: {:?}", e.kind()).as_bytes()),
            }
        }
    }
    *hash.finalize().as_bytes()
}

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());

type Files = HashMap<(ReplacementHash, &'static str), File>;

static FOLDER_B: OnceLock<Files> = OnceLock::new();
static HEAP_B: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());

thread_local! {
    static BANK_B: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct BankScope(bool);

impl Drop for BankScope {
    fn drop(&mut self) {
        BANK_B.set(self.0);
    }
}

pub(crate) fn in_bank_b<R>(f: impl FnOnce() -> R) -> R {
    let _scope = BankScope(BANK_B.replace(true));
    f()
}

#[cfg(test)]
pub(crate) fn in_bank_b_now() -> bool {
    BANK_B.get()
}

fn heap_of(bank_b: bool) -> &'static std::sync::Mutex<Vec<ReplacementHash>> {
    if bank_b { &HEAP_B } else { &HEAP }
}

fn files_b(value: Option<&std::ffi::OsStr>) -> Result<Option<Files>, String> {
    let Some(value) = value.filter(|v| v.to_str().is_none_or(|text| !text.trim().is_empty())) else {
        return Ok(None);
    };
    match named_folder(value) {
        Some(dir) if !value.to_str().is_some_and(off_value) => {
            let _ = READ_IDENTITY_B.set(folder_identity(&dir));
            read(&dir).map(compact).map(Some).map_err(|e| format!("LARP_SHADER_REPLACE_B: {e}"))
        }
        _ => Ok(Some(HashMap::new())),
    }
}

pub(crate) fn open_b(value: Option<&std::ffi::OsStr>) -> Result<bool, String> {
    let Some(files) = files_b(value)? else {
        return Ok(false);
    };
    let without_wide = files.values().filter(|file| file.wide.is_none()).count();
    if without_wide > 0 {
        tracing::warn!(
            without_wide,
            "dual_pso: bank 1's folder has replacements with no variant for the wide view heap, so both banks run \
             with the portable view heap"
        );
    }
    tracing::info!(files = files.len(), "dual_pso: bank 1's replacement shaders read (LARP_SHADER_REPLACE_B)");
    let _ = FOLDER_B.set(files);
    Ok(true)
}

fn same(a: &File, b: &File) -> bool {
    let same_variant = |a: &Option<Box<File>>, b: &Option<Box<File>>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same(a, b),
        _ => false,
    };
    a.bytes == b.bytes
        && a.views == b.views
        && a.heap == b.heap
        && a.packed_shifts == b.packed_shifts
        && a.quad_fallback == b.quad_fallback
        && a.v1_table_abi == b.v1_table_abi
        && format!("{:?}", a.interface) == format!("{:?}", b.interface)
        && same_variant(&a.wide, &b.wide)
        && same_variant(&a.od, &b.od)
}

pub(crate) fn differs(hash: &str, stage: &str) -> bool {
    let Some(of_b) = FOLDER_B.get() else {
        return false;
    };
    let Some(key) = entry_key(hash, stage) else {
        return false;
    };
    differs_between(FOLDER.get().and_then(|f| f.as_ref().ok()), of_b, key)
}

fn differs_between(of_a: Option<&Files>, of_b: &Files, key: (ReplacementHash, &'static str)) -> bool {
    match (of_a.and_then(|files| files.get(&key)), of_b.get(&key)) {
        (None, None) => false,
        (Some(a), Some(b)) => !same(a, b),
        _ => true,
    }
}

pub(crate) fn replaced_in_bank_b(hash: &str, stage: &str) -> bool {
    in_bank_b(|| entry(hash, stage).is_some())
}

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

fn entry_key(hash: &str, stage: &str) -> Option<(ReplacementHash, &'static str)> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    Some((ReplacementHash::parse(hash)?, stage))
}

fn entry(hash: &str, stage: &str) -> Option<&'static File> {
    files().get(&entry_key(hash, stage)?)
}

fn pick_heap_variant(file: &File) -> Option<&File> {
    if larp_shader::emit::view_heap_limit() == (1 << 21) - 1 {
        return file.wide.as_deref();
    }
    Some(file)
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    entry(hash, stage).and_then(pick_heap_variant)
}

/// Reads the folder, once. Called at the start of `larp run` and
/// `translate`, before any program is translated; each stops on the error,
/// which names the folders looked for.
pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            if switched_off() {
                tracing::info!(
                    "shader replacements: off (LARP_SHADER_REPLACE=0), every shader is the translation's"
                );
                return Ok(HashMap::new());
            }
            folder().and_then(|dir| {
                // Before the files load: an edit while reading changes this, so it fails closed.
                let _ = READ_IDENTITY.set(folder_identity(&dir));
                read(&dir).map(compact)
            })
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// `LARP_SHADER_REPLACE=0` (or `off`): no replacement is read and every
/// shader is the translation's, to tell a fault that goes with a
/// replacement from one that does not without moving the folder.
fn switched_off() -> bool {
    std::env::var("LARP_SHADER_REPLACE").is_ok_and(|v| off_value(&v))
}

/// Whether a `LARP_SHADER_REPLACE` value is an off value: `0`, `off` or
/// `none`, in any case, the spaces around it left out. (`OFF` was taken
/// for a folder of that name, and `larp run` stopped at the start.)
fn off_value(value: &str) -> bool {
    let value = value.trim();
    ["0", "off", "none"].iter().any(|off| value.eq_ignore_ascii_case(off))
}

/// The folder a `LARP_SHADER_REPLACE` value names, the spaces around it
/// left out: a cmd line's `set X=<folder> && ...` keeps the one before
/// `&&`, no Windows name ends in a space, and the folder with it could not
/// be read, which stopped `larp run` at the start. Spaces alone name none
/// (the default folders are looked for, as when it is unset).
fn named_folder(value: &std::ffi::OsStr) -> Option<PathBuf> {
    match value.to_str() {
        Some(text) => Some(text.trim()).filter(|t| !t.is_empty()).map(PathBuf::from),
        None => Some(PathBuf::from(value)),
    }
}

/// The usable files, read by [`open`] at the start.
fn files() -> &'static HashMap<(ReplacementHash, &'static str), File> {
    of_bank(FOLDER_B.get(), BANK_B.get(), || {
        FOLDER.get().and_then(|f| f.as_ref().ok()).expect("shader_replace::open succeeded at the start")
    })
}

fn of_bank<'a>(of_b: Option<&'a Files>, bank_b: bool, of_a: impl FnOnce() -> &'a Files) -> &'a Files {
    match of_b {
        Some(of_b) if bank_b => of_b,
        _ => of_a(),
    }
}

/// Active replacements that cannot be used with the wide descriptor heap.
pub(super) fn missing_wide_variants() -> usize {
    FOLDER
        .get()
        .and_then(|folder| folder.as_ref().ok())
        .map_or(0, |files| files.values().filter(|file| file.wide.is_none()).count())
        + FOLDER_B.get().map_or(0, |files| files.values().filter(|file| file.wide.is_none()).count())
}

/// The replacements' folder: `LARP_SHADER_REPLACE` when set (and not
/// [`switched_off`]), else the
/// first that exists of [`candidates`].
fn folder() -> Result<PathBuf, String> {
    let exe_res = std::env::current_exe();
    let looked = exe_res
        .as_deref()
        .ok()
        .map(|exe| candidates(exe.parent().unwrap_or(Path::new("."))))
        .unwrap_or_default();
    let taken = if let Some(dir) = std::env::var_os("LARP_SHADER_REPLACE").as_deref().and_then(named_folder) {
        dir
    } else {
        if let Err(e) = exe_res {
            return Err(format!("no replacement shaders: the executable's folder is not known ({e})"));
        }
        first_folder(&looked).ok_or_else(|| {
            let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
            format!(
                "no replacement shaders: none of these folders exists: {} (LARP_SHADER_REPLACE=<folder> names another)",
                looked.join(", ")
            )
        })?
    };
    // #2918 / #3232: a set that lost, or that the search path never reached, was invisible.
    tracing::info!(folder = %taken.display(), "shader replacements: the folder taken");
    let cwd = std::env::current_dir().ok();
    let others = other_sets(&taken, &looked, cwd.as_deref());
    if !others.is_empty() {
        let others: Vec<String> = others.iter().map(|d| d.display().to_string()).collect();
        tracing::info!(
            folders = %others.join(", "),
            "shader replacements: these other sets exist and are not the one taken"
        );
    }
    Ok(taken)
}

/// Where the replacements' folder is looked for, in order, from the
/// executable's folder `at`: beside the executable (a distribution's
/// layout), then the build tree's `target\shader-replace`, which `build.rs`
/// writes: one level up from `target\<profile>\` (a plain `cargo build`,
/// as the README builds) and two levels up from `target\<target>\<profile>\`
/// (a build with `--target`).
fn candidates(at: &Path) -> Vec<PathBuf> {
    [Some(at), at.parent(), at.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(|d| d.join("shader-replace"))
        .collect()
}

fn first_folder(looked: &[PathBuf]) -> Option<PathBuf> {
    looked.iter().find(|d| d.is_dir()).cloned()
}

/// The sets that exist and are not `taken`: the candidates that were not chosen,
/// and the checkout's own build output when the working directory `cwd` is a
/// repository root -- a set a package's layout never searches (#2918). Named in
/// the log only: the folder taken stays unchanged.
fn other_sets(taken: &Path, looked: &[PathBuf], cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut others: Vec<PathBuf> =
        looked.iter().filter(|dir| dir.as_path() != taken && dir.is_dir()).cloned().collect();
    let built = cwd
        .and_then(checkout_build_output)
        .filter(|built| built != taken && !others.contains(built));
    if let Some(built) = built {
        others.push(built);
    }
    others
}

/// A checkout's own `target\shader-replace`, when `cwd` is the repository root
/// (`Cargo.toml` beside it). `build.rs` writes that folder.
fn checkout_build_output(cwd: &Path) -> Option<PathBuf> {
    let built = cwd.join("target").join("shader-replace");
    (cwd.join("Cargo.toml").is_file() && built.is_dir()).then_some(built)
}

fn read(dir: &Path) -> Result<HashMap<(String, &'static str), File>, String> {
    let (files, refused) = read_counted(dir)?;
    REFUSED.fetch_add(refused, Relaxed);
    Ok(files)
}

fn read_counted(dir: &Path) -> Result<(HashMap<(String, &'static str), File>, u64), String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    // The names as this pass saw them, for the warning below (no second listing).
    let names = file_names(&paths);
    let (declarations, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "views"));
    let (interfaces, paths): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| e == "interface"));
    let (lists, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| is_hash_list(p));
    for path in paths {
        match load(&path) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for path in declarations {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for path in interfaces {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let declared = key(name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface(&path)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    let listed_in = |name: &str| {
        lists.iter().find(|p| p.file_name().is_some_and(|n| n == name)).map(|p| hash_list(p)).unwrap_or_default()
    };
    let listed = listed_in(PACKED_SHIFTS_LIST);
    mark_packed_shifts(&mut files, &listed);
    let quad_listed = listed_in(QUAD_FALLBACK_LIST);
    mark_quad_fallback(&mut files, &quad_listed);
    let v1_listed = listed_in(V1_TABLE_ABI_LIST);
    mark_v1_table_abi(&mut files, &v1_listed);
    attach_variants(dir, &mut files, &mut refused);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        packed_shifts_listed = listed.len(),
        with_packed_shifts = files.values().filter(|f| f.packed_shifts).count(),
        quad_fallback_listed = quad_listed.len(),
        with_quad_fallback = files.values().filter(|f| f.quad_fallback).count(),
        v1_table_abi_listed = v1_listed.len(),
        with_v1_table_abi = files.values().filter(|f| f.v1_table_abi).count(),
        refused,
        "shader replacements: folder read"
    );
    if let Some(why) = nothing_usable(files.len(), &names) {
        tracing::warn!(folder = %dir.display(), "shader replacements: {why}");
    }
    Ok((files, refused))
}

const PACKED_SHIFTS_LIST: &str = "packed_shifts.txt";
const QUAD_FALLBACK_LIST: &str = "quad_fallback.txt";
const V1_TABLE_ABI_LIST: &str = "v1_table_abi.txt";

fn is_hash_list(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == PACKED_SHIFTS_LIST || name == QUAD_FALLBACK_LIST || name == V1_TABLE_ABI_LIST)
}

fn hash_list(path: &Path) -> HashSet<ReplacementHash> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(file = %path.display(), "hash list unreadable ({e}); it lists no replacement");
            return HashSet::new();
        }
    };
    let (listed, bad_lines) = parse_hash_list(&text);
    for line in bad_lines {
        tracing::warn!(file = %path.display(), line, "hash list: not 16 hex digits, line skipped");
    }
    listed
}

fn parse_hash_list(text: &str) -> (HashSet<ReplacementHash>, Vec<usize>) {
    let mut listed = HashSet::new();
    let mut bad_lines = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        match ReplacementHash::parse(&line.to_ascii_lowercase()) {
            Some(hash) => {
                listed.insert(hash);
            }
            None => bad_lines.push(n + 1),
        }
    }
    (listed, bad_lines)
}

fn mark_packed_shifts(files: &mut HashMap<(String, &'static str), File>, listed: &HashSet<ReplacementHash>) {
    for ((hash, _), file) in files.iter_mut() {
        file.packed_shifts = ReplacementHash::parse(hash).is_some_and(|hash| listed.contains(&hash));
    }
}

fn plain(file: &File) -> bool {
    file.views.is_empty() && !file.heap && file.interface.is_none()
}

fn mark_v1_table_abi(files: &mut HashMap<(String, &'static str), File>, listed: &HashSet<ReplacementHash>) {
    for ((hash, _), file) in files.iter_mut() {
        let is_listed = ReplacementHash::parse(hash).is_some_and(|hash| listed.contains(&hash));
        file.v1_table_abi = is_listed && plain(file);
        if is_listed && !file.v1_table_abi {
            tracing::warn!(
                file = %file.path.display(),
                "v1 table ABI list: ignored for a replacement that has structure views, heap structures or an \
                 interface"
            );
        }
    }
}

fn mark_quad_fallback(files: &mut HashMap<(String, &'static str), File>, listed: &HashSet<ReplacementHash>) {
    for ((hash, stage), file) in files.iter_mut() {
        let is_listed = ReplacementHash::parse(hash).is_some_and(|hash| listed.contains(&hash));
        file.quad_fallback = is_listed && *stage == "pixel" && plain(file);
        if is_listed && !file.quad_fallback {
            tracing::warn!(
                file = %file.path.display(),
                "quad fallback list: ignored for a replacement that is not a pixel program or has structure views, \
                 heap structures or an interface"
            );
        }
    }
}

/// Whether draws with a quad sample mask of replaced program `hash` of `stage` run the
/// translation's quad mask variant: its hash is in the folder's `quad_fallback.txt` and its
/// replacement is a pixel program with no structure views, heap structures or interface.
pub fn quad_fallback(hash: &str, stage: &str) -> bool {
    entry(hash, stage).is_some_and(|file| file.quad_fallback)
}

fn load_variant(path: &Path, base: &File, label: &str, refused: &mut u64) -> Option<File> {
    if !path.is_file() {
        return None;
    }
    match load(path) {
        Ok((_, mut variant)) => {
            variant.views.clone_from(&base.views);
            variant.interface.clone_from(&base.interface);
            variant.heap = base.heap;
            variant.packed_shifts = base.packed_shifts;
            variant.quad_fallback = base.quad_fallback;
            variant.v1_table_abi = base.v1_table_abi;
            Some(variant)
        }
        Err(why) => {
            *refused += 1;
            tracing::warn!(file = %path.display(), "{label} shader replacement refused: {why}");
            None
        }
    }
}

fn compact(
    files: HashMap<(String, &'static str), File>,
) -> HashMap<(ReplacementHash, &'static str), File> {
    files
        .into_iter()
        .map(|((hash, stage), file)| {
            let hash =
                ReplacementHash::parse(&hash).expect("key() validated the replacement hash");
            ((hash, stage), file)
        })
        .collect()
}

/// A variant inherits the portable file's interface and structure views.
/// Only installed replacements qualify, so removing one also removes its variant.
fn attach_variants(dir: &Path, files: &mut HashMap<(String, &'static str), File>, refused: &mut u64) {
    for file in files.values_mut() {
        let fname = file
            .path
            .file_name()
            .expect("loaded from the folder")
            .to_owned();
        file.wide = load_variant(&dir.join("heap-2097152").join(&fname), file, "wide", refused).map(Box::new);
        if let Some(mut od) = load_variant(&dir.join("nvidia-od").join(&fname), file, "-Od", refused) {
            od.wide = load_variant(
                &dir.join("nvidia-od").join("heap-2097152").join(&fname),
                file,
                "-Od wide",
                refused,
            )
            .map(Box::new);
            file.od = Some(Box::new(od));
        }
    }
}

/// The file names of `paths` (those that are not valid Unicode left out).
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().filter_map(|p| p.file_name()?.to_str().map(str::to_owned)).collect()
}

/// Whether `name` is an HLSL source, by its extension in any case.
fn is_hlsl(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))
}

/// Why a folder that gave no usable replacement deserves a warning: every
/// program then runs as translated, and the ray tracing programs among them
/// (the distant shadow traces, the shadow rays, the VBuffer trace) walk the
/// console's own structures, which nothing builds under host ray tracing, so
/// their effects silently miss (`rt::walks_unbuilt`). The usual cause is
/// naming the HLSL sources (`shaders\replace`) in place of the compiled
/// folder the build writes (`target\shader-replace`). `None` when something
/// is usable.
fn nothing_usable(usable: usize, names: &[String]) -> Option<String> {
    if usable > 0 {
        return None;
    }
    let sources = names.iter().filter(|n| is_hlsl(n)).count();
    Some(if sources > 0 {
        format!(
            "no usable replacement: the folder holds {sources} HLSL sources (.hlsl), not compiled .dxil files; \
             name the compiled folder the build writes (target\\shader-replace, or bin\\shader-replace in the \
             package). Without them ray traced shadows and reflections are missing"
        )
    } else {
        "no usable replacement in the folder: every program runs as translated, and ray traced shadows and \
         reflections are missing (LARP_SHADER_REPLACE=0 is the way to run without them on purpose)"
            .to_owned()
    })
}

#[cfg(test)]
#[test]
fn a_folder_of_sources_or_of_nothing_is_warned_about_and_a_usable_one_is_not() {
    let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let sources = names(&["002e93a6cc2aa355.compute.hlsl", "002e93a6cc2aa355.compute.views"]);
    assert!(nothing_usable(0, &sources).is_some_and(|w| w.contains("1 HLSL sources") && w.contains("target\\shader-replace")));
    assert!(nothing_usable(0, &names(&[])).is_some_and(|w| w.contains("no usable replacement in the folder")));
    assert_eq!(nothing_usable(85, &sources), None);
    // Any case of the extension.
    assert!(nothing_usable(0, &names(&["002E93A6CC2AA355.COMPUTE.HLSL"])).is_some_and(|w| w.contains("1 HLSL sources")));
}

#[cfg(test)]
#[test]
fn a_folder_of_hlsl_sources_reads_as_nothing_usable_and_its_names_give_the_hint() {
    let dir = std::env::temp_dir().join(format!("larp-shader-replace-sources-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["002e93a6cc2aa355.compute.hlsl", "02737aba304c298a.compute.HLSL", "002e93a6cc2aa355.compute.views"] {
        std::fs::write(dir.join(name), b"// source, not a container").unwrap();
    }
    let files = read(&dir).expect("a readable folder");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
    paths.sort();
    let warning = nothing_usable(files.len(), &file_names(&paths));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(files.is_empty());
    assert!(warning.is_some_and(|w| w.contains("2 HLSL sources") && w.contains("target\\shader-replace")));
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(String, &'static str, ShaderKind)> {
    name.strip_suffix(suffix)
        .and_then(|stem| stem.split_once('.'))
        .filter(|(hash, _)| ReplacementHash::parse(hash).is_some())
        .and_then(|(hash, stage)| STAGES.iter().find(|s| s.0 == stage).map(|s| (hash.to_owned(), s.0, s.1)))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(path: &Path) -> Result<(Vec<View>, bool), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface(path: &Path) -> Result<Interface, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load(path: &Path) -> Result<((String, &'static str), File), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = key(name, ".dxil") else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest = larp_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        path: path.to_owned(),
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        packed_shifts: false,
        quad_fallback: false,
        v1_table_abi: false,
        interface: None,
        wide: None,
        od: None,
    };
    Ok(((hash, stage), file))
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// Whether a graphics `replacement` uses the same 16-bit vs 32-bit signature
/// widths per register and mask as `translated` across `ISG1`, `OSG1` and `PSG1`.
/// Compute stages and `.interface`-only replacements (`translated` empty) have
/// no translated inter-stage signature to compare against.
fn signatures_compatible(stage: &str, translated: &[u8], replacement: &[u8]) -> bool {
    if !matches!(stage, "vertex" | "pixel" | "mesh") || translated.is_empty() {
        return true;
    }
    let parse_rows = |dxil: &[u8], fourcc: FourCC| -> Option<Vec<(u32, u8, bool)>> {
        let c = Container::parse(dxil).ok()?;
        let Some(part) = c.part(fourcc) else {
            return Some(Vec::new());
        };
        let d = part.data;
        if d.len() < 8 {
            return None;
        }
        let count = u32::from_le_bytes(d[0..4].try_into().ok()?) as usize;
        let base = u32::from_le_bytes(d[4..8].try_into().ok()?) as usize;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let at = base.checked_add(32 * i)?;
            if at + 32 > d.len() {
                return None;
            }
            let comp = u32::from_le_bytes(d[at + 16..at + 20].try_into().ok()?);
            let reg = u32::from_le_bytes(d[at + 20..at + 24].try_into().ok()?);
            let mask = d[at + 24];
            if reg != u32::MAX {
                out.push((reg, mask, (4..=6).contains(&comp)));
            }
        }
        Some(out)
    };
    for fourcc in [FourCC::ISG1, FourCC::OSG1, FourCC::PSG1] {
        let (Some(a), Some(b)) = (parse_rows(translated, fourcc), parse_rows(replacement, fourcc)) else {
            return false;
        };
        for &(ra, ma, half_a) in &a {
            for &(rb, mb, half_b) in &b {
                if ra == rb && (ma & mb) != 0 && half_a != half_b {
                    return false;
                }
            }
        }
    }
    true
}

/// Whether a container binds the raw-view shift table (`t<SLOT_SHIFTS> space1`).
fn reads_shifts(bindings: &[Binding]) -> bool {
    bindings.iter().any(|b| {
        b.kind == 4
            && !b.structure
            && b.space == ROOT_CBV_SPACE
            && (b.lower..=b.upper).contains(&u32::from(larp_shader::emit::SLOT_SHIFTS))
    })
}

fn settle_shifts(file: &File, with: &mut HostShader) -> bool {
    let reads = reads_shifts(&file.bindings);
    let keep_packed = file.packed_shifts && with.packed_shifts;
    with.packed_shifts = keep_packed;
    // Translated shaders built with `W9-PR2692` unpack shifts from `SLOT_TABLES`
    // and drop `SLOT_SHIFTS`; keep declaring it for replacements that bind `t253`.
    if reads && !with.root_srvs.contains(&SLOT_SHIFTS) {
        with.root_srvs.push(SLOT_SHIFTS);
    }
    keep_packed
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn settle_tables(file: &File, host: &mut HostShader) {
    if !file.v1_table_abi {
        // The replacement's own code says how it reads its views: no place is
        // shown an unsigned twin for it (`crate::halves`).
        host.half_views.clear();
        host.half_accesses = 0;
        // And it takes every entry of its tables as a view's slot alone: none
        // is named by its bytes' place for it
        // (`larp_shader::emit::BYTES_IN_HEAP`).
        host.slot_views = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| (u.slot, larp_shader::emit::EVERY_ENTRY))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
}

fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvidiaShadowPolicy {
    UseO3,
    UseOd,
    SkipByOverride,
    SkipMissingOd,
}

/// Selects how `191ecaed66eea3b1` (`CS_ShadowRenderTiledCascades`) is loaded:
/// - Only NVIDIA Blackwell (`RTX 50xx`) on `616.00..621.00` triggers `ptxas` OOM
///   (#249/#230/#520/#750); it automatically selects the `-Od` sidecar (falling back to
///   `SkipMissingOd` if `nvidia-od/` is absent).
/// - Ada/Ampere/Turing (`#1201`) keep the `-O3` replacement so blocky shadows do not regress.
/// - `LARP_NVIDIA_SHADOW_REPLACE` overrides: `1`/`o3`/`on`, `od`, or `0`/`off`/`skip`.
fn nvidia_shadow_policy(
    hash: &str,
    stage: &str,
    env_override: Option<&str>,
    driver_version: Option<u32>,
    is_blackwell: bool,
    has_od: bool,
) -> NvidiaShadowPolicy {
    if stage != "compute" || hash != "191ecaed66eea3b1" {
        return NvidiaShadowPolicy::UseO3;
    }
    match env_override.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "o3" | "on") => return NvidiaShadowPolicy::UseO3,
        Some("od") => {
            return if has_od {
                NvidiaShadowPolicy::UseOd
            } else {
                NvidiaShadowPolicy::UseO3
            };
        }
        Some("0" | "off" | "skip") => return NvidiaShadowPolicy::SkipByOverride,
        _ => {}
    }
    if is_blackwell && driver_version.is_some_and(|v| (61600..62100).contains(&v)) {
        return if has_od {
            NvidiaShadowPolicy::UseOd
        } else {
            NvidiaShadowPolicy::SkipMissingOd
        };
    }
    NvidiaShadowPolicy::UseO3
}

/// Reads NVIDIA driver/Blackwell metadata only if the host D3D12 device is
/// already initialized. Offline `larp translate` runs without a host device and
/// must not lazily initialize D3D12 here, because host creation mutates the
/// process-wide `HOST_MAX_WAVE` mid-run (#3238 / #3256).
fn initialized_nvidia_shadow_info<T>(
    host: Option<&T>,
    inspect: impl FnOnce(&T) -> (Option<u32>, bool),
) -> (Option<u32>, bool) {
    match host {
        Some(host) => inspect(host),
        None => (None, false),
    }
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let base = entry(hash, stage)?;
    let o3_variant = pick_heap_variant(base);
    let od_variant = base.od.as_deref().and_then(pick_heap_variant);
    let env = std::env::var("LARP_NVIDIA_SHADOW_REPLACE").ok();
    let file = if stage == "compute" && hash == "191ecaed66eea3b1" {
        let (ver, blackwell) = initialized_nvidia_shadow_info(crate::host::host_if_initialized(), |h| {
            (h.nvidia_driver_version(), h.is_nvidia_blackwell())
        });
        match nvidia_shadow_policy(hash, stage, env.as_deref(), ver, blackwell, od_variant.is_some()) {
            NvidiaShadowPolicy::SkipByOverride => {
                tracing::warn!(hash, "shader replacement skipped by LARP_NVIDIA_SHADOW_REPLACE override");
                return None;
            }
            NvidiaShadowPolicy::SkipMissingOd => {
                if let Some(version) = ver {
                    tracing::warn!(
                        hash,
                        driver = format_args!("{}.{:02}", version / 100, version % 100),
                        "shader replacement skipped on NVIDIA Blackwell 616-620 driver (nvidia-od sidecar missing; set LARP_NVIDIA_SHADOW_REPLACE=1 to force)"
                    );
                } else {
                    tracing::warn!(hash, "shader replacement skipped (nvidia-od sidecar missing)");
                }
                return None;
            }
            NvidiaShadowPolicy::UseOd => {
                let driver = ver.map_or_else(|| "override".to_owned(), |v| format!("{}.{:02}", v / 100, v % 100));
                tracing::info!(
                    hash,
                    driver = %driver,
                    "shader replacement using -Od variant for 191ecaed66eea3b1 on NVIDIA Blackwell 616-620 driver to avoid compiler OOM (#249) while keeping shadow fixes (#1201/#1215)"
                );
                od_variant?
            }
            NvidiaShadowPolicy::UseO3 => {
                if env
                    .as_deref()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("od"))
                    && od_variant.is_none()
                {
                    tracing::warn!(
                        hash,
                        stage,
                        "LARP_NVIDIA_SHADOW_REPLACE=od requested, but nvidia-od variant is missing; falling back to default replacement"
                    );
                }
                o3_variant?
            }
        }
    } else {
        o3_variant?
    };
    let mut with = match with_views(host, &file.views) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    let keep_packed = settle_shifts(file, &mut with);
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    if (larp_shader::emit::mesh_f16_intrinsic_sram_enabled() || larp_shader::emit::mesh_fp16_io_enabled())
        && !signatures_compatible(stage, &with.dxil, &file.bytes)
    {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: signature component width differs from translation under native 16-bit IO; the translation is used"
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    settle_tables(file, host);
    REPLACED.fetch_add(1, Relaxed);
    if file.heap {
        let mut heap = heap_of(BANK_B.get()).lock().unwrap_or_else(|e| e.into_inner());
        let hash = ReplacementHash::parse(hash).expect("entry validated the replacement hash");
        if !heap.contains(&hash) {
            heap.push(hash);
        }
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        packed_shifts = keep_packed,
        v1_table_abi = file.v1_table_abi,
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if larp_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
        dxil: Vec::new(),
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
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            s.filter |= 0x80;
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    heap_structures_in(hash, false)
}

pub(crate) fn heap_structures_in(hash: &str, bank_b: bool) -> bool {
    ReplacementHash::parse(hash).is_some_and(|hash| {
        heap_of(bank_b)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&hash)
    })
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    use super::{NvidiaShadowPolicy, nvidia_shadow_policy};

    fn file(bytes: &[u8]) -> super::File {
        super::File {
            path: std::path::PathBuf::from("0123456789abcdef.pixel.dxil"),
            bytes: bytes.to_vec(),
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            packed_shifts: false,
            quad_fallback: false,
            v1_table_abi: false,
            interface: None,
            wide: None,
            od: None,
        }
    }

    fn translated_host(packed_shifts: bool) -> larp_shader::emit::HostShader {
        larp_shader::emit::HostShader {
            stage: larp_shader::HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![larp_shader::emit::SLOT_TABLES],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            packed_shifts,
        }
    }

    fn replacement(listed: bool, binds_t253: bool) -> super::File {
        let t253 = super::Binding {
            kind: 4,
            space: larp_shader::emit::ROOT_CBV_SPACE,
            lower: u32::from(larp_shader::emit::SLOT_SHIFTS),
            upper: u32::from(larp_shader::emit::SLOT_SHIFTS),
            structure: false,
        };
        super::File {
            packed_shifts: listed,
            bindings: if binds_t253 { vec![t253] } else { Vec::new() },
            ..file(b"code")
        }
    }

    fn settled(listed: bool, binds_t253: bool, translated_packed: bool) -> (bool, larp_shader::emit::HostShader) {
        let mut host = translated_host(translated_packed);
        let kept = super::settle_shifts(&replacement(listed, binds_t253), &mut host);
        assert_eq!(kept, host.packed_shifts);
        (kept, host)
    }

    #[test]
    fn an_unlisted_replacement_never_keeps_packed_shifts() {
        use larp_shader::emit::{SLOT_SHIFTS, SLOT_TABLES};
        let (kept, host) = settled(false, false, true);
        assert!(!kept && !host.packed_shifts);
        assert_eq!(host.root_srvs, vec![SLOT_TABLES]);
        let (kept, host) = settled(false, true, true);
        assert!(!kept && !host.packed_shifts);
        assert_eq!(host.root_srvs, vec![SLOT_TABLES, SLOT_SHIFTS]);
    }

    #[test]
    fn a_listed_replacement_that_binds_t253_keeps_packed_shifts_and_declares_slot_shifts() {
        use larp_shader::emit::{SLOT_SHIFTS, SLOT_TABLES};
        let (kept, host) = settled(true, true, true);
        assert!(kept && host.packed_shifts);
        assert_eq!(host.root_srvs, vec![SLOT_TABLES, SLOT_SHIFTS]);
        let mut declared = translated_host(true);
        declared.root_srvs.push(SLOT_SHIFTS);
        assert!(super::settle_shifts(&replacement(true, true), &mut declared));
        assert_eq!(declared.root_srvs, vec![SLOT_TABLES, SLOT_SHIFTS]);
        let (kept, host) = settled(true, true, false);
        assert!(!kept && !host.packed_shifts);
        assert_eq!(host.root_srvs, vec![SLOT_TABLES, SLOT_SHIFTS]);
    }

    #[test]
    fn a_listed_replacement_without_t253_keeps_packed_shifts_of_a_packed_translation() {
        use larp_shader::emit::SLOT_TABLES;
        let (kept, host) = settled(true, false, true);
        assert!(kept && host.packed_shifts);
        assert_eq!(host.root_srvs, vec![SLOT_TABLES]);
    }

    #[test]
    fn a_listed_replacement_stays_unpacked_when_the_translation_is_unpacked() {
        use larp_shader::emit::SLOT_TABLES;
        let (kept, host) = settled(true, false, false);
        assert!(!kept && !host.packed_shifts);
        assert_eq!(host.root_srvs, vec![SLOT_TABLES]);
    }

    #[test]
    fn the_packed_shifts_list_takes_hex_hashes_in_any_case_and_skips_comments_and_bad_lines() {
        use super::{ReplacementHash, parse_hash_list};
        let text = "# W10-R3 factory\n\n191ECAED66EEA3B1\n  002e93a6cc2aa355  # hot\nnot-a-hash\n0123\n002e93a6cc2aa355\n";
        let (listed, bad_lines) = parse_hash_list(text);
        let expected: std::collections::HashSet<ReplacementHash> = ["191ecaed66eea3b1", "002e93a6cc2aa355"]
            .into_iter()
            .map(|h| ReplacementHash::parse(h).unwrap())
            .collect();
        assert_eq!(listed, expected);
        assert_eq!(bad_lines, vec![5, 6]);
        let (empty, none_bad) = parse_hash_list("");
        assert!(empty.is_empty() && none_bad.is_empty());
    }

    #[test]
    fn only_listed_hashes_are_marked_and_the_list_is_no_replacement() {
        use super::{ReplacementHash, is_hash_list, mark_packed_shifts};
        let mut files = std::collections::HashMap::new();
        files.insert(("191ecaed66eea3b1".to_owned(), "compute"), file(b"listed"));
        files.insert(("002e93a6cc2aa355".to_owned(), "compute"), super::File { packed_shifts: true, ..file(b"legacy") });
        let listed = [ReplacementHash::parse("191ecaed66eea3b1").unwrap()].into_iter().collect();
        mark_packed_shifts(&mut files, &listed);
        assert!(files[&("191ecaed66eea3b1".to_owned(), "compute")].packed_shifts);
        assert!(!files[&("002e93a6cc2aa355".to_owned(), "compute")].packed_shifts);
        assert!(is_hash_list(std::path::Path::new("dir/packed_shifts.txt")));
        assert!(is_hash_list(std::path::Path::new("dir/quad_fallback.txt")));
        assert!(is_hash_list(std::path::Path::new("dir/v1_table_abi.txt")));
        assert!(!is_hash_list(std::path::Path::new("dir/191ecaed66eea3b1.compute.dxil")));
        assert!(!super::same(&file(b"code"), &super::File { packed_shifts: true, ..file(b"code") }));
    }

    #[test]
    fn only_listed_plain_pixel_replacements_take_the_quad_fallback() {
        use super::{Interface, ReplacementHash, View, mark_quad_fallback};
        let view = View { k: 0, slot: 1, dword: 8, positions: false };
        let mut files = std::collections::HashMap::new();
        let plain = ("64ea0f3428db6a24".to_owned(), "pixel");
        let unlisted = ("7bdefdfde461f6e3".to_owned(), "pixel");
        let with_views = ("7c649c422f6208e4".to_owned(), "pixel");
        let with_heap = ("c3f65a5eb6b8cbb3".to_owned(), "pixel");
        let with_interface = ("0123456789abcdef".to_owned(), "pixel");
        let compute = ("191ecaed66eea3b1".to_owned(), "compute");
        files.insert(plain.clone(), file(b"plain"));
        files.insert(unlisted.clone(), super::File { quad_fallback: true, ..file(b"unlisted") });
        files.insert(with_views.clone(), super::File { views: vec![view], ..file(b"views") });
        files.insert(with_heap.clone(), super::File { heap: true, ..file(b"heap") });
        files.insert(with_interface.clone(), super::File { interface: Some(Interface::default()), ..file(b"iface") });
        files.insert(compute.clone(), file(b"compute"));
        let listed = [&plain, &with_views, &with_heap, &with_interface, &compute]
            .into_iter()
            .map(|(hash, _)| ReplacementHash::parse(hash).unwrap())
            .collect();
        mark_quad_fallback(&mut files, &listed);
        assert!(files[&plain].quad_fallback);
        for key in [&unlisted, &with_views, &with_heap, &with_interface, &compute] {
            assert!(!files[key].quad_fallback, "{key:?}");
        }
        assert!(!super::same(&file(b"code"), &super::File { quad_fallback: true, ..file(b"code") }));
    }

    fn v1_host() -> larp_shader::emit::HostShader {
        use larp_shader::RootType;
        use larp_shader::emit::UserData;
        larp_shader::emit::HostShader {
            user_data: vec![
                UserData { index: 0, slot: 3, root: RootType::Table, dword: 0 },
                UserData { index: 1, slot: 5, root: RootType::Table, dword: 0 },
                UserData { index: 2, slot: 7, root: RootType::Constants, dword: 0 },
            ],
            half_views: vec![(3, 16)],
            half_accesses: 4,
            lds_meetings: [2, 1],
            slot_views: vec![(3, 2), (5, 9)],
            ..translated_host(true)
        }
    }

    fn settled_tables(listed: bool, with: impl FnOnce(super::File) -> super::File) -> larp_shader::emit::HostShader {
        use super::ReplacementHash;
        let key = ("64ea0f3428db6a24".to_owned(), "mesh");
        let mut files = std::collections::HashMap::new();
        files.insert(key.clone(), with(file(b"code")));
        let listed: std::collections::HashSet<_> =
            if listed { [ReplacementHash::parse(&key.0).unwrap()].into_iter().collect() } else { Default::default() };
        super::mark_v1_table_abi(&mut files, &listed);
        let mut host = v1_host();
        super::settle_tables(&files[&key], &mut host);
        host
    }

    #[test]
    fn a_listed_plain_replacement_keeps_the_translation_table_abi() {
        let host = settled_tables(true, |f| f);
        let translated = v1_host();
        assert_eq!(host.slot_views, translated.slot_views);
        assert_eq!(host.half_views, translated.half_views);
        assert_eq!(host.half_accesses, translated.half_accesses);
        assert_eq!(host.lds_meetings, [0; 2]);
    }

    #[test]
    fn unlisted_or_structured_replacements_take_every_table_entry_as_a_slot() {
        use larp_shader::emit::EVERY_ENTRY;
        let cases: [(&str, bool, fn(super::File) -> super::File); 4] = [
            ("unlisted", false, |f| f),
            ("views", true, |f| super::File { views: vec![super::View { k: 0, slot: 1, dword: 8, positions: false }], ..f }),
            ("heap", true, |f| super::File { heap: true, ..f }),
            ("interface", true, |f| super::File { interface: Some(super::Interface::default()), ..f }),
        ];
        for (name, listed, with) in cases {
            let host = settled_tables(listed, with);
            assert_eq!(host.slot_views, vec![(3, EVERY_ENTRY), (5, EVERY_ENTRY)], "{name}");
            assert!(host.half_views.is_empty(), "{name}");
            assert_eq!(host.half_accesses, 0, "{name}");
            assert_eq!(host.lds_meetings, [0; 2], "{name}");
        }
        assert!(!super::same(&file(b"code"), &super::File { v1_table_abi: true, ..file(b"code") }));
    }

    #[test]
    fn a_folder_with_only_a_v1_table_abi_list_reads_with_nothing_refused_by_it() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-shader-replace-v1-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("v1_table_abi.txt"), "64ea0f3428db6a24\n").unwrap();
        let read = super::read_counted(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let (files, refused) = read.expect("a readable folder");
        assert!(files.is_empty());
        assert_eq!(refused, 0);
    }

    #[test]
    fn a_folder_with_only_a_quad_fallback_list_reads_with_nothing_refused_by_it() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-shader-replace-quad-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("quad_fallback.txt"), "64ea0f3428db6a24\n").unwrap();
        let read = super::read_counted(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let (files, refused) = read.expect("a readable folder");
        assert!(files.is_empty());
        assert_eq!(refused, 0);
    }

    #[test]
    fn a_folder_with_only_a_packed_shifts_list_reads_with_nothing_refused_by_it() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-shader-replace-packed-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("packed_shifts.txt"), "191ecaed66eea3b1\n").unwrap();
        let read = super::read_counted(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let (files, refused) = read.expect("a readable folder");
        assert!(files.is_empty());
        assert_eq!(refused, 0);
    }

    #[test]
    fn two_banks_replace_a_program_alike_only_with_the_same_file_in_every_part() {
        use super::{Interface, View, same};
        let view = View { k: 1, slot: 2, dword: 3, positions: false };
        assert!(same(&file(b"code"), &file(b"code")));
        assert!(!same(&file(b"code"), &file(b"other")));
        assert!(!same(&file(b"code"), &super::File { views: vec![view], ..file(b"code") }));
        assert!(!same(&file(b"code"), &super::File { heap: true, ..file(b"code") }));
        let strides = Some(Interface { strides: true, ..Interface::default() });
        assert!(!same(&file(b"code"), &super::File { interface: strides, ..file(b"code") }));
        let wide = |bytes: &[u8]| super::File { wide: Some(Box::new(file(bytes))), ..file(b"code") };
        assert!(same(&wide(b"wide"), &wide(b"wide")));
        assert!(!same(&wide(b"wide"), &wide(b"wider")));
        assert!(!same(&wide(b"wide"), &file(b"code")));
        let od = |bytes: &[u8]| super::File { od: Some(Box::new(file(bytes))), ..file(b"code") };
        assert!(same(&od(b"od"), &od(b"od")));
        assert!(!same(&od(b"od"), &od(b"o3")));
        assert!(!same(&file(b"code"), &od(b"od")));
        let elsewhere = super::File { path: std::path::PathBuf::from("b/0123456789abcdef.pixel.dxil"), ..file(b"code") };
        assert!(same(&file(b"code"), &elsewhere));
    }

    #[test]
    fn each_bank_keeps_its_own_list_of_programs_that_pick_structures_from_the_heap() {
        use super::{ReplacementHash, heap_of, heap_structures, heap_structures_in};
        let (of_a, of_b) = ("00000000000000a0", "00000000000000b0");
        heap_of(false).lock().unwrap().push(ReplacementHash::parse(of_a).unwrap());
        heap_of(true).lock().unwrap().push(ReplacementHash::parse(of_b).unwrap());
        assert!(heap_structures(of_a) && heap_structures_in(of_a, false));
        assert!(!heap_structures_in(of_a, true));
        assert!(heap_structures_in(of_b, true));
        assert!(!heap_structures(of_b) && !heap_structures_in(of_b, false));
    }

    #[test]
    fn the_second_bank_scope_ends_with_its_call_and_nests() {
        use super::{in_bank_b, in_bank_b_now};
        assert!(!in_bank_b_now());
        assert!(in_bank_b(in_bank_b_now));
        assert!(in_bank_b(|| {
            assert!(in_bank_b(in_bank_b_now));
            in_bank_b_now()
        }));
        assert!(!in_bank_b_now());
    }

    #[test]
    fn the_second_bank_folder_is_none_unset_empty_when_off_and_an_error_when_unreadable() {
        use super::files_b;
        use std::ffi::OsStr;
        assert!(files_b(None).unwrap().is_none());
        assert!(files_b(Some(OsStr::new("  "))).unwrap().is_none());
        for off in ["0", "off", " NONE "] {
            assert!(files_b(Some(OsStr::new(off))).unwrap().is_some_and(|files| files.is_empty()), "{off}");
        }
        let why = files_b(Some(OsStr::new("no-such-folder-for-bank-1"))).err().unwrap();
        assert!(why.starts_with("LARP_SHADER_REPLACE_B: "), "{why}");
        assert!(why.contains("no-such-folder-for-bank-1"), "{why}");
    }

    #[test]
    fn replacement_folder_is_looked_for_beside_the_exe_then_in_both_build_tree_layouts() {
        use std::path::Path;
        let repo = Path::new("repo");
        let target = repo.join("target");
        // `cargo build --release -p larp`: target\release\larp.exe, and build.rs
        // writes target\shader-replace, one level up.
        let plain = target.join("release");
        assert_eq!(
            super::candidates(&plain),
            vec![
                plain.join("shader-replace"),
                target.join("shader-replace"),
                repo.join("shader-replace"),
            ]
        );
        // `--target x86_64-pc-windows-msvc`: target\<target>\release\larp.exe,
        // two levels up, as before.
        let explicit = target.join("x86_64-pc-windows-msvc").join("release");
        assert_eq!(super::candidates(&explicit)[2], target.join("shader-replace"));
    }

    #[test]
    fn the_sets_that_lose_or_are_never_searched_are_named_and_the_taken_one_is_not() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("larp-shader-replace-others-{}-{unique}", std::process::id()));
        let repo = root.join("repo");
        let package_bin = root.join("Larp").join("bin");
        let packaged = package_bin.join("shader-replace");
        let sibling = root.join("Larp").join("shader-replace");
        let built = repo.join("target").join("shader-replace");
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::create_dir_all(&built).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
        let looked = vec![packaged.clone(), sibling.clone()];
        let from_checkout = super::other_sets(&packaged, &looked, Some(&repo));
        let from_package = super::other_sets(&packaged, &looked, Some(&package_bin));
        let candidate_copy = super::other_sets(&packaged, &looked, Some(&repo));
        let deduplicated = super::other_sets(&built, &[packaged.clone(), built.clone()], Some(&repo));
        let alone = super::other_sets(&packaged, std::slice::from_ref(&packaged), None);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(from_checkout, vec![sibling.clone(), built.clone()]);
        assert_eq!(from_package, vec![sibling]);
        assert_eq!(candidate_copy, from_checkout);
        assert_eq!(deduplicated, vec![packaged]);
        assert!(alone.is_empty());
    }

    #[test]
    fn no_set_that_exists_is_reported_as_none() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("larp-shader-replace-none-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let looked = vec![root.join("bin").join("shader-replace"), root.join("target").join("shader-replace")];
        let taken = super::first_folder(&looked);
        let others = super::other_sets(&root, &looked, Some(&root));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(taken, None);
        assert!(others.is_empty());
    }

    #[test]
    fn nvidia_shadow_info_skips_uninitialized_host_without_creating_device() {
        use std::sync::OnceLock;
        const H: &str = "191ecaed66eea3b1";

        let uninitialized: OnceLock<Option<(Option<u32>, bool)>> = OnceLock::new();
        let mut called = false;
        let (ver, blackwell) = super::initialized_nvidia_shadow_info(
            uninitialized.get().and_then(Option::as_ref),
            |&(v, b)| {
                called = true;
                (v, b)
            },
        );
        assert!(!called);
        assert!(uninitialized.get().is_none());
        assert_eq!((ver, blackwell), (None, false));
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, ver, blackwell, true),
            NvidiaShadowPolicy::UseO3
        );
        assert_eq!(
            nvidia_shadow_policy(H, "compute", Some("od"), ver, blackwell, true),
            NvidiaShadowPolicy::UseOd
        );

        let initialized: OnceLock<Option<(Option<u32>, bool)>> = OnceLock::new();
        let _ = initialized.set(Some((Some(61714), true)));
        let (ver, blackwell) = super::initialized_nvidia_shadow_info(
            initialized.get().and_then(Option::as_ref),
            |&(v, b)| (v, b),
        );
        assert_eq!((ver, blackwell), (Some(61714), true));
        assert_eq!(
            nvidia_shadow_policy(H, "compute", None, ver, blackwell, true),
            NvidiaShadowPolicy::UseOd
        );
    }

    #[test]
    fn replacement_hash_uses_inline_u64_and_preserves_filename_format() {
        assert_eq!(
            std::mem::size_of::<super::ReplacementHash>(),
            std::mem::size_of::<u64>()
        );
        let hash = super::ReplacementHash::parse("191ecaed66eea3b1").unwrap();
        assert_eq!(hash.0, 0x191ecaed66eea3b1);

        assert!(super::ReplacementHash::parse("191ECAED66EEA3B1").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3").is_none());
        assert!(super::ReplacementHash::parse("191ecaed66eea3bZ").is_none());
        let (parsed, stage, _) = super::key("191ecaed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(super::ReplacementHash::parse(&parsed), Some(hash));
        assert_eq!(stage, "compute");
        assert!(super::key("191ECAED66EEA3B1.compute.dxil", ".dxil").is_none());
    }

    #[test]
    fn nvidia_shadow_policy_scopes_oom_workaround_to_blackwell_and_selects_od() {
        const H: &str = "191ecaed66eea3b1";
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61742), false, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(61692), false, false), NvidiaShadowPolicy::UseO3);

        for drv in [61656, 61664, 61692, 61714] {
            assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(drv), true, true), NvidiaShadowPolicy::UseOd);
            assert_eq!(
                nvidia_shadow_policy(H, "compute", None, Some(drv), true, false),
                NvidiaShadowPolicy::SkipMissingOd
            );
        }

        assert_eq!(nvidia_shadow_policy(H, "compute", None, Some(62147), true, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", None, None, true, true), NvidiaShadowPolicy::UseO3);

        assert_eq!(nvidia_shadow_policy(H, "compute", Some("1"), Some(61664), true, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("o3"), Some(61664), true, true), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, true), NvidiaShadowPolicy::UseOd);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("od"), Some(61742), false, false), NvidiaShadowPolicy::UseO3);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(61742), false, true), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("off"), Some(62147), true, true), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy(H, "compute", Some("0"), Some(62147), true, true), NvidiaShadowPolicy::SkipByOverride);
        assert_eq!(nvidia_shadow_policy("07c93bfb77fecebb", "compute", Some("0"), Some(61664), true, true), NvidiaShadowPolicy::UseO3);
    }

    #[test]
    fn reads_shifts_detects_raw_slot_shifts_srv_only() {
        use super::{Binding, reads_shifts};
        use larp_shader::emit::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_TABLES};
        let raw_shifts = Binding {
            kind: 4,
            space: ROOT_CBV_SPACE,
            lower: u32::from(SLOT_SHIFTS),
            upper: u32::from(SLOT_SHIFTS),
            structure: false,
        };
        assert!(reads_shifts(&[raw_shifts]));
        assert!(reads_shifts(&[Binding { lower: u32::from(SLOT_TABLES), ..raw_shifts }]));
        assert!(!reads_shifts(&[Binding { structure: true, ..raw_shifts }]));
        assert!(!reads_shifts(&[Binding { kind: 7, ..raw_shifts }]));
        assert!(!reads_shifts(&[Binding { space: 0, ..raw_shifts }]));
        assert!(!reads_shifts(&[Binding { lower: u32::from(SLOT_TABLES), upper: u32::from(SLOT_TABLES), ..raw_shifts }]));
    }

    // Replacement HLSL source-text tests are omitted in the zero-asset repository
    // (see ASSET-POLICY.md); runtime loading and PSV0 checks remain covered above.
}

#[cfg(test)]
mod env_tests {
    use super::{named_folder, off_value};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn the_off_values_are_read_whatever_their_case_and_spaces() {
        for v in ["0", "off", "none", "OFF", "Off", " None ", "0 "] {
            assert!(off_value(v), "{v:?} turns the replacements off");
        }
        for v in ["1", r"D:\shaders", "offline"] {
            assert!(!off_value(v), "{v:?} is not an off value");
        }
    }

    #[test]
    fn a_named_folder_is_taken_without_the_spaces_around_it() {
        // `set LARP_SHADER_REPLACE=D:\x && larp ...` in cmd keeps the space
        // before `&&`; Windows names never end in a space.
        assert_eq!(named_folder(OsStr::new(r"D:\larp\shader-replace ")), Some(PathBuf::from(r"D:\larp\shader-replace")));
        assert_eq!(named_folder(OsStr::new(r"D:\larp\shader-replace")), Some(PathBuf::from(r"D:\larp\shader-replace")));
        // Only spaces: as if unset, the default folders are looked for.
        assert_eq!(named_folder(OsStr::new("  ")), None);
    }
}


#[cfg(test)]
mod fp16_io_replace_tests {
    use super::*;

    fn minimal_container(kind: u32, isg1_comp: Option<u32>) -> Vec<u8> {
        let bitcode = b"BC\xc0\xde\x00\x00\x00\x00";
        let mut dxil = Vec::new();
        dxil.extend(((kind << 16) | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend_from_slice(bitcode);

        let mut psv0 = Vec::new();
        psv0.extend(48u32.to_le_bytes());
        psv0.extend([0u8; 48]);
        psv0.extend(0u32.to_le_bytes());

        let mut parts: Vec<([u8; 4], Vec<u8>)> = vec![(*b"PSV0", psv0), (*b"DXIL", dxil)];
        if let Some(comp) = isg1_comp {
            let mut sig = Vec::new();
            sig.extend(1u32.to_le_bytes());
            sig.extend(8u32.to_le_bytes());
            for v in [0u32, 40, 0, 0, comp, 1] {
                sig.extend(v.to_le_bytes());
            }
            sig.extend([0x0f, 0x0f, 0, 0]);
            sig.extend(0u32.to_le_bytes());
            sig.extend_from_slice(b"TEXCOORD\0\0\0\0");
            parts.insert(0, (*b"ISG1", sig));
        }

        let table = 32 + 4 * parts.len();
        let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"DXBC");
        out.extend([0u8; 16]);
        out.extend(1u16.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend((total as u32).to_le_bytes());
        out.extend((parts.len() as u32).to_le_bytes());
        let mut off = table;
        for (_, d) in &parts {
            out.extend((off as u32).to_le_bytes());
            off += 8 + d.len();
        }
        for (fourcc, d) in &parts {
            out.extend_from_slice(fourcc);
            out.extend((d.len() as u32).to_le_bytes());
            out.extend_from_slice(d);
        }
        let digest = larp_shader::emit::container_digest(&out);
        out[4..20].copy_from_slice(&digest);
        out
    }

    #[test]
    fn the_second_bank_reads_its_own_folder_and_differs_where_its_files_do() {
        let root = std::env::temp_dir().join(format!("larp-shader-replace-banks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir_a, dir_b) = (root.join("a"), root.join("b"));
        let (alike, changed, only_a, only_b, neither) =
            ("00000000000000a1", "00000000000000a2", "00000000000000a3", "00000000000000a4", "00000000000000a5");
        let (code, other) = (minimal_container(0, Some(3)), minimal_container(0, Some(6)));
        assert_ne!(code, other);
        for (dir, written) in
            [(&dir_a, [(alike, &code), (changed, &code), (only_a, &code)]), (&dir_b, [(alike, &code), (changed, &other), (only_b, &code)])]
        {
            std::fs::create_dir_all(dir).unwrap();
            for (hash, bytes) in written {
                std::fs::write(dir.join(format!("{hash}.pixel.dxil")), bytes).unwrap();
            }
        }
        let of_a = compact(read(&dir_a).unwrap());
        let of_b = files_b(Some(dir_b.as_os_str())).unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let key = |hash| entry_key(hash, "pixel").unwrap();
        let mut held: Vec<&str> =
            [alike, changed, only_a, only_b, neither].into_iter().filter(|hash| of_b.contains_key(&key(hash))).collect();
        held.sort_unstable();
        assert_eq!(held, [alike, changed, only_b]);
        assert_eq!(of_b[&key(changed)].bytes, other);
        assert_eq!(of_a[&key(changed)].bytes, code);
        let differing: Vec<bool> = [alike, changed, only_a, only_b, neither]
            .into_iter()
            .map(|hash| differs_between(Some(&of_a), &of_b, key(hash)))
            .collect();
        assert_eq!(differing, [false, true, true, true, false]);
        let with_no_first: Vec<bool> =
            [alike, changed, only_a, only_b, neither].into_iter().map(|hash| differs_between(None, &of_b, key(hash))).collect();
        assert_eq!(with_no_first, [true, true, false, true, false]);
        assert!(std::ptr::eq(of_bank(Some(&of_b), true, || &of_a), &of_b));
        assert!(std::ptr::eq(of_bank(Some(&of_b), false, || &of_a), &of_a));
        assert!(std::ptr::eq(of_bank(None, true, || &of_a), &of_a));
        assert!(std::ptr::eq(of_bank(None, false, || &of_a), &of_a));
    }

    #[test]
    fn apply_accepts_interface_only_compute_replacement_under_mesh_fp16_io() {
        let dir = std::env::temp_dir().join(format!("larp-shader-replace-fp16-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cs_hash = "0123456789abcdef";
        let cs_dxil = minimal_container(5, None);
        std::fs::write(dir.join(format!("{cs_hash}.compute.dxil")), &cs_dxil).unwrap();
        std::fs::write(dir.join(format!("{cs_hash}.compute.interface")), "strides\n").unwrap();

        let ps_hash = "fedcba9876543210";
        let ps_32bit_dxil = minimal_container(0, Some(3));
        std::fs::write(dir.join(format!("{ps_hash}.pixel.dxil")), &ps_32bit_dxil).unwrap();

        let folder = read(&dir).expect("replacement folder read");
        assert!(folder.get(&(cs_hash.to_owned(), "compute")).is_some());

        assert!(folder.get(&(ps_hash.to_owned(), "pixel")).is_some());
        larp_shader::emit::with_mesh_fp16_io(false, || {
            assert!(signatures_compatible("compute", &[], &cs_dxil));
            assert!(signatures_compatible("compute", &minimal_container(5, None), &cs_dxil));
            assert!(signatures_compatible("pixel", &[], &ps_32bit_dxil));
        });
        larp_shader::emit::with_mesh_fp16_io(true, || {
            assert!(signatures_compatible("compute", &[], &cs_dxil));
            assert!(signatures_compatible("compute", &minimal_container(5, None), &cs_dxil));
            assert!(signatures_compatible("pixel", &[], &ps_32bit_dxil));
            assert!(!signatures_compatible("pixel", &minimal_container(0, Some(6)), &ps_32bit_dxil));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
