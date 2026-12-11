//! `larp`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod advisor;
mod agility;
mod async_mask;
mod dstorage_nopoll;
mod census;
mod copyback;
mod heap_events;
mod hooks;
mod host_name;
mod hud_virtual;
mod inspect;
mod mips;
mod mods;
#[cfg(windows)]
mod nvprofile;
mod pieces;
mod run;
mod shader;
mod shaderdump;
mod subrender;
mod translate;
mod ziplogs;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

/// The process's global allocator: mimalloc v3 (bundled by `mimalloc`, no
/// CRT `malloc` override) so multi-threaded translation and recording avoid
/// Windows system-heap lock contention (PR #2100).
#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "diagnostics")]
#[global_allocator]
static HEAP: larp_gpu::Counting<mimalloc::MiMalloc> = larp_gpu::Counting(mimalloc::MiMalloc);

#[cfg(all(windows, target_env = "msvc"))]
mod mimalloc_large_pages_preinit {
    const MI_OPTION_ALLOW_LARGE_OS_PAGES: std::ffi::c_int = 6;

    unsafe extern "C" {
        fn mi_option_enable(option: std::ffi::c_int);
        #[link_name = "?_mi_process_is_initialized@@3_NA"]
        static MI_PROCESS_IS_INITIALIZED: u8;
    }

    fn mimalloc_initialized() -> bool {
        unsafe { std::ptr::read_volatile(&raw const MI_PROCESS_IS_INITIALIZED) != 0 }
    }

    fn arm_large_os_pages(mimalloc_initialized: bool, wanted_and_granted: impl FnOnce() -> bool) -> bool {
        if mimalloc_initialized || !wanted_and_granted() {
            return false;
        }
        unsafe {
            mi_option_enable(MI_OPTION_ALLOW_LARGE_OS_PAGES);
        }
        larp_core::large_pages::record_mimalloc_armed(true);
        true
    }

    unsafe extern "C" fn larp_mimalloc_large_pages_preinit() -> i32 {
        arm_large_os_pages(mimalloc_initialized(), larp_core::large_pages::preinit_probe_raw);
        0
    }

    #[used]
    #[unsafe(link_section = ".CRT$XIM")]
    static PREINIT: unsafe extern "C" fn() -> i32 = larp_mimalloc_large_pages_preinit;

    #[cfg(test)]
    mod tests {
        use super::{MI_OPTION_ALLOW_LARGE_OS_PAGES, arm_large_os_pages, mimalloc_initialized};
        use std::sync::atomic::{AtomicU8, Ordering};

        unsafe extern "C" {
            fn mi_option_is_enabled(option: std::ffi::c_int) -> bool;
        }

        static SEEN_AT_CRT_XIM: AtomicU8 = AtomicU8::new(0);

        unsafe extern "C" fn note_mimalloc_state_at_crt_xim() -> i32 {
            SEEN_AT_CRT_XIM.store(1 + u8::from(mimalloc_initialized()), Ordering::Relaxed);
            0
        }

        #[used]
        #[unsafe(link_section = ".CRT$XIM")]
        static NOTE: unsafe extern "C" fn() -> i32 = note_mimalloc_state_at_crt_xim;

        #[test]
        fn mimalloc_has_already_initialized_when_crt_xim_initializers_run() {
            assert_eq!(SEEN_AT_CRT_XIM.load(Ordering::Relaxed), 2, "1: .CRT$XIM ran before mimalloc's TLS-callback init, 0: never ran");
        }

        #[test]
        fn large_os_pages_are_never_armed_after_mimalloc_initialized() {
            let mut probed = false;
            let armed = arm_large_os_pages(mimalloc_initialized(), || {
                probed = true;
                true
            });
            assert!(!armed, "arming after init only flips arena eager commit on Windows, never large pages");
            assert!(!probed, "the privilege probe must not run once mimalloc has initialized");
            assert!(!unsafe { mi_option_is_enabled(MI_OPTION_ALLOW_LARGE_OS_PAGES) });
        }
    }
}

#[derive(Parser)]
#[command(
    name = "larp",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    /// Display language (e.g. en, de, fr, es, pl, pt-BR, ru, tr, zh-CN, zh-TW, auto).
    #[arg(long, global = true, value_name = "TAG")]
    lang: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the game directory
    /// (`LARP_GAME_DIR`).
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`LARP_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
    },
    /// Translate the shader containers found and write each one's DXIL
    /// under the hash the logs name it by (`<hash>.<stage>.dxil`), with an
    /// index of all of them (`index.tsv`). A run's
    /// `cache\pipelines\created-shaders.bin` holds every container the
    /// title made. `LARP_HOST_MAX_WAVE=32` translates as for a card whose
    /// waves have 32 lanes (NVIDIA, Intel), as it does for `translate`.
    ShaderDump {
        paths: Vec<PathBuf>,
        /// The folder the files go to (made if it is not there).
        #[arg(long, value_name = "FOLDER")]
        out: PathBuf,
        /// Only the containers of these hashes (16 hex digits, as the log
        /// and `LARP_CARD_TIMES`' rows name them); may be given more than
        /// once. Without it, every container found.
        #[arg(long = "hash", value_name = "HASH")]
        hashes: Vec<String>,
        /// Also write each console container (`<hash>.container`, which
        /// `shader-info --disasm` reads).
        #[arg(long)]
        containers: bool,
        /// Also write each DXIL's disassembly (`<hash>.<stage>.ll`), by
        /// `dxc.exe -dumpbin` (the one beside the validator: `LARP_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        disasm: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory). Without
        /// it, the one chosen in the settings menu, else Series X.
        #[arg(long, value_enum)]
        console: Option<Console>,
        /// The title's budget for streamed memory (texture levels and
        /// geometry) in MB, in place of the one it sets for the console it
        /// sees: for a card with less memory than that console. Lower
        /// only; the title drops levels to fit.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        stream_budget: Option<u64>,
        /// The budget of the card's memory the layer goes by, in MB, in
        /// place of the system's where it is lower: for a card other
        /// programs share, or to run as a smaller card.
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        card_budget: Option<u64>,
        /// Write what the run measured to this file as JSON, every second
        /// and when the title exits (`LARP_BENCH_JSON` when not given).
        #[arg(long, value_name = "PATH")]
        bench_json: Option<PathBuf>,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Show the paths the environment gives (`LARP_GAME_DIR`,
    /// `LARP_CACHE_DIR`, `LARP_DATA_DIR`) and check them.
    Config,
    /// Bundle the latest logs and settings into a `.zip` with the Windows
    /// username stripped out for safe bug reports.
    ZipLogs,
    /// Inspect or set NVIDIA's shader heap (driver setting `0x001ABC0F`) to
    /// 1024 or 2048 MiB to prevent `0x887A0005` Device Lost crashes.
    #[cfg(windows)]
    NvProfile {
        /// Set the shader heap to 1024 or 2048 MiB (requires Administrator).
        #[arg(long, value_name = "MB")]
        mb: Option<u32>,
        /// Remove the "Larp (shader heap)" profile (requires Administrator).
        #[arg(long)]
        remove: bool,
        /// Extra executable names to include alongside `larp.exe`.
        #[arg(long = "exe", value_name = "EXE")]
        exes: Vec<String>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

const MAX_BUDGET_MB: u64 = 1_048_576;

fn parse_budget_mb(value: &str) -> Result<u64, String> {
    let mb = value
        .parse::<u64>()
        .map_err(|_| format!("budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"))?;
    if (1..=MAX_BUDGET_MB).contains(&mb) {
        Ok(mb)
    } else {
        Err(format!(
            "budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"
        ))
    }
}

// The shader crate reads its own LARP_OPT_ACTIVE flags. Seed the proven launch
// settings before translation while keeping its source and cache fingerprint intact.
fn shader_opt_spec(spec: &str) -> Result<String, String> {
    let named = larp_core::opts::parse(spec)?;
    let mut merged = spec.trim().to_owned();
    for id in ["W6-MESH-F16-INTRINSIC-SRAM", "W5-RAYQUERY-DEAD-LDS", "W5-E2-LDS-PRELOAD"] {
        if !named.contains_key(id) {
            if !merged.is_empty() {
                merged.push(',');
            }
            merged.push_str(id);
            merged.push_str("=1");
        }
    }
    Ok(merged)
}

#[cfg(test)]
#[test]
fn launch_keeps_explicit_shader_opt_outs() {
    let defaults = shader_opt_spec("").unwrap();
    assert_eq!(defaults.matches("=1").count(), 3);
    for entry in defaults.split(',') {
        let (id, _) = entry.split_once('=').unwrap();
        let spec = format!("{id}=0,W7-INDIRECT-NOSPLIT=0");
        let merged = shader_opt_spec(&spec).unwrap();
        assert!(merged.starts_with(&spec));
        assert_eq!(merged.matches("=1").count(), 2);
        assert!(larp_core::opts::parse(&merged).is_ok());
    }
}

fn main() -> Result<()> {
    agility::choose();
    larp_core::logging::init();
    larp_core::opts::init().map_err(anyhow::Error::msg)?;
    let shader_env = larp_core::opts::ENV;
    let shader_flags = std::env::var(shader_env).unwrap_or_default();
    let shader_defaults = shader_opt_spec(&shader_flags).map_err(anyhow::Error::msg)?;
    if shader_defaults != shader_flags {
        // SAFETY: larp runs on Windows, where updating the process environment is thread-safe.
        unsafe { std::env::set_var(shader_env, shader_defaults) };
    }
    larp_core::opts::consult_registered();
    let _ = larp_core::large_pages::init();
    larp_tracy::thread_name("larp-main");
    larp_tracy::wait_for_profiler();
    let cli = Cli::parse();
    larp_core::i18n::initialize(cli.lang.as_deref());
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
        } => {
            // `LARP_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            // there, with the end of the title's slots that follows from it.
            if let Some(n) = view_limit_from_env(std::env::var("LARP_VIEW_LIMIT").ok().as_deref()) {
                larp_hle::translate_as_host(n);
            }
            translate::run(paths, validate, pipelines, list, jobs.map(std::num::NonZeroUsize::get))
        }
        Command::ShaderDump {
            paths,
            out,
            hashes,
            containers,
            disasm,
            jobs,
        } => {
            // As for `translate`: the view heap's cap of the host translated for.
            if let Some(n) = view_limit_from_env(std::env::var("LARP_VIEW_LIMIT").ok().as_deref()) {
                larp_hle::translate_as_host(n);
            }
            let jobs = jobs.map(std::num::NonZeroUsize::get);
            shaderdump::run(paths, shaderdump::Options { out, hashes, containers, disasm, jobs })
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            bench_json,
            title_args,
        } => {
            // First thing on the execute path, before anything that can load a
            // DLL: `menu_choices` below queries NVIDIA's API, and `nvapi64.dll`
            // pulls in a `winmm.dll` proxy beside larp.exe as its own
            // dependency. A proxy or mod reads the process' name once, in its
            // `DllMain`, so `LARP_HOST_NAME` (see `host_name::apply`) has to
            // be in place by then, or a patch gated on that name stays off.
            let host = execute.then(host_name::apply);
            // The start options chosen in the settings menu, where the
            // environment and the command line leave them.
            let (stream_budget, card_budget) = run::menu_choices(&exe, stream_budget, card_budget);
            if let Some(host) = host {
                advisor::check();
                mods::load_all(host);
            }
            let bench_json = bench_json
                .or_else(|| std::env::var_os("LARP_BENCH_JSON").map(PathBuf::from))
                .filter(|path| !path.as_os_str().is_empty());
            run::run(
                &exe,
                unimplemented,
                strict,
                execute,
                console,
                stream_budget,
                card_budget,
                bench_json,
                &title_args,
            )
        }
        Command::Config => show_config(),
        Command::ZipLogs => ziplogs::run(),
        #[cfg(windows)]
        Command::NvProfile { mb, remove, exes } => {
            let own = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let names = nvprofile::exe_names(own.as_deref(), &exes);
            if remove {
                nvprofile::remove()
            } else if let Some(mb) = mb {
                nvprofile::install(mb, &names)
            } else {
                nvprofile::status(&names)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_budget_mb, Cli};
    use clap::Parser;

    #[test]
    fn budget_parser_accepts_positive_values_without_shift_overflow() {
        assert_eq!(parse_budget_mb("1").unwrap(), 1);
        assert_eq!(parse_budget_mb("1048576").unwrap(), 1_048_576);
        assert!(parse_budget_mb("0").is_err());
        assert!(parse_budget_mb("1048577").is_err());
        assert!(parse_budget_mb("18446744073709551615").is_err());
    }

    #[test]
    fn run_budgets_reject_zero_and_values_above_one_tib() {
        for option in ["--stream-budget", "--card-budget"] {
            for value in ["0", "1048577"] {
                let parsed = Cli::try_parse_from(["larp", "run", "game.exe", option, value]);
                assert!(parsed.is_err(), "{option} {value} should be rejected");
            }
        }
        assert!(Cli::try_parse_from([
            "larp",
            "run",
            "game.exe",
            "--stream-budget",
            "1048576",
            "--card-budget",
            "1"
        ])
        .is_ok());
    }
}

fn show_config() -> Result<()> {
    let cfg = larp_core::Config::load()?;
    let game = match &cfg.game_dir {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    let tag = larp_core::i18n::language();
    let lang_name = larp_core::i18n::language_name(tag).unwrap_or(tag);
    println!("language    : {tag} ({lang_name})");
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = larp_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn translate_requires_a_positive_worker_count() {
    let zero = Cli::try_parse_from(["larp", "translate", "--jobs", "0"]);
    assert_eq!(zero.err().unwrap().kind(), clap::error::ErrorKind::ValueValidation);
    assert!(Cli::try_parse_from(["larp", "translate", "--jobs", "1"]).is_ok());
    assert!(Cli::try_parse_from(["larp", "translate"]).is_ok());
}

/// Paths given on the command line, or the game directory (`LARP_GAME_DIR`).
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    use anyhow::Context;

    let paths = if paths.is_empty() {
        vec![larp_core::Config::load()?.game_dir.context("no paths given and LARP_GAME_DIR is not set")?]
    } else {
        paths
    };
    for root in &paths {
        std::fs::metadata(root).with_context(|| format!("opening scan root {}", root.display()))?;
    }
    Ok(paths)
}

#[cfg(test)]
#[test]
fn scans_report_a_missing_root_even_when_another_exists() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let missing = file.join("missing");
    assert!(default_paths(vec![file.clone()]).is_ok());
    let err = default_paths(vec![file, missing.clone()]).unwrap_err();
    assert!(err.to_string().contains(&*missing.to_string_lossy()));
}

/// Parses the diagnostic null-slot override. Trim shell-added whitespace, as other LARP switches do.
fn view_limit_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod view_limit_tests {
    use super::view_limit_from_env;

    #[test]
    fn view_limit_accepts_shell_whitespace() {
        assert_eq!(view_limit_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("\t1024\n")), Some(1024));
    }

    #[test]
    fn view_limit_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(view_limit_from_env(value), None, "{value:?}");
        }
    }
}
