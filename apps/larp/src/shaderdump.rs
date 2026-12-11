//! Translated shaders written out for reading: every container found (as
//! `translate` finds them; a run's `created-shaders.bin` under the cache's
//! `pipelines` folder holds every one the title made) goes through the
//! translator as the layer runs it, and its DXIL is written under the hash
//! the logs name the program by (`mesh 89a622617919c92a` in a frame line's
//! `LARP_CARD_TIMES` rows is `89a622617919c92a.mesh.dxil`), with an index
//! of all of them. A program the layer replaces with code of its own
//! (`shader-replace`) is written as translated, not as replaced.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use larp_shader::HwStage;
use larp_shader::emit::validator::Validator;

use crate::shader::{MAX_FILE, sources};

/// What `shader-dump` was asked for besides its paths.
pub struct Options {
    /// The folder the files go to.
    pub out: PathBuf,
    /// The hashes asked for; none: every container found.
    pub hashes: Vec<String>,
    /// Also the console containers.
    pub containers: bool,
    /// Also the DXIL's disassembly.
    pub disasm: bool,
    pub jobs: Option<usize>,
}

/// One container's outcome: a row of the index.
struct Row {
    hash: String,
    /// The stage as the logs name it; empty for one that did not translate.
    stage: &'static str,
    container: usize,
    dxil: usize,
    error: String,
}

/// The stage's word in the logs' names of a program (`larp-gpu`'s
/// pipelines; `emit::translate` makes no other stage).
fn stage_name(stage: HwStage) -> &'static str {
    match stage {
        HwStage::Vs => "vertex",
        HwStage::Ps => "pixel",
        HwStage::Cs => "compute",
        HwStage::Ms => "mesh",
        HwStage::Ls => "ls",
        HwStage::Hs => "hull",
        HwStage::Es => "es",
        HwStage::Gs => "geometry",
    }
}

/// The hashes asked for as the logs write them (16 hex digits, lower
/// case). One that is no such hash is refused: it would find nothing, and
/// the run would end as if there were nothing to find.
fn wanted(hashes: &[String]) -> Result<HashSet<String>> {
    hashes
        .iter()
        .map(|h| {
            let h = h.trim().to_ascii_lowercase();
            if h.len() != 16 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("--hash {h}: a container's hash is 16 hex digits, as the log names it");
            }
            Ok(h)
        })
        .collect()
}

/// `dxc.exe` beside the validator's `dxil.dll` (`LARP_DXIL`, else the
/// newest Windows SDK's).
fn dxc() -> Result<PathBuf> {
    let dll = Validator::default_path().context("no dxil.dll (LARP_DXIL, or a Windows SDK) to find dxc.exe beside")?;
    let exe = dll.with_file_name("dxc.exe");
    if !exe.is_file() {
        bail!("no dxc.exe beside {}", dll.display());
    }
    Ok(exe)
}

/// The index: a line per container, by hash.
fn index(mut rows: Vec<Row>) -> String {
    rows.sort_by(|a, b| a.hash.cmp(&b.hash));
    let mut text = String::from("hash\tstage\tcontainer_bytes\tdxil_bytes\terror\n");
    for r in &rows {
        let stage = if r.stage.is_empty() { "-" } else { r.stage };
        // (a `String` takes every write)
        let _ = writeln!(text, "{}\t{stage}\t{}\t{}\t{}", r.hash, r.container, r.dxil, r.error);
    }
    text
}

/// Translates one container and writes what was asked for of it.
fn dump(bytes: &[u8], hash: String, o: &Options, dxc: Option<&Path>) -> Result<Row> {
    let write = |name: String, data: &[u8]| {
        let file = o.out.join(name);
        std::fs::write(&file, data).with_context(|| format!("writing {}", file.display()))?;
        Ok::<PathBuf, anyhow::Error>(file)
    };
    if o.containers {
        write(format!("{hash}.container"), bytes)?;
    }
    let host = match larp_shader::emit::translate(bytes) {
        Ok(host) => host,
        Err(e) => return Ok(Row { hash, stage: "", container: bytes.len(), dxil: 0, error: e.to_string() }),
    };
    let stage = stage_name(host.stage);
    let file = write(format!("{hash}.{stage}.dxil"), &host.dxil)?;
    if let Some(dxc) = dxc {
        let listed = std::process::Command::new(dxc)
            .arg("-dumpbin")
            .arg(&file)
            .output()
            .with_context(|| format!("running {}", dxc.display()))?;
        if !listed.status.success() {
            bail!("{} -dumpbin {}: {}", dxc.display(), file.display(), String::from_utf8_lossy(&listed.stderr).trim());
        }
        write(format!("{hash}.{stage}.ll"), &listed.stdout)?;
    }
    Ok(Row { hash, stage, container: bytes.len(), dxil: host.dxil.len(), error: String::new() })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn run(paths: Vec<PathBuf>, o: Options) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let wanted = wanted(&o.hashes)?;
    // As `translate` does: the forms of a host whose waves have at most
    // that many lanes (the runtime's on such a card).
    if let Some(n) = crate::translate::host_max_wave_from_env(std::env::var("LARP_HOST_MAX_WAVE").ok().as_deref()) {
        larp_shader::emit::set_host_max_wave(n);
    }
    let dxc = o.disasm.then(dxc).transpose()?;
    std::fs::create_dir_all(&o.out).with_context(|| format!("making {}", o.out.display()))?;
    let threads = o.jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let seen = Mutex::new(HashSet::new());
    let rows = Mutex::new(Vec::new());
    let failed = Mutex::new(None);
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let Some(bytes) = job.bytes() else {
                                continue;
                            };
                            let full = blake3::hash(&bytes);
                            let hash = full.to_hex()[..16].to_owned();
                            if !wanted.is_empty() && !wanted.contains(&hash) || !lock(&seen).insert(full) {
                                continue;
                            }
                            match dump(&bytes, hash, &o, dxc.as_deref()) {
                                Ok(row) => lock(&rows).push(row),
                                Err(e) => *lock(&failed) = Some(e),
                            }
                        }
                    });
                }
            });
        }
    }
    if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(e);
    }
    let rows = rows.into_inner().unwrap_or_else(|e| e.into_inner());
    let found: HashSet<&str> = rows.iter().map(|r| r.hash.as_str()).collect();
    let mut missing: Vec<&str> = wanted.iter().map(String::as_str).filter(|h| !found.contains(h)).collect();
    missing.sort_unstable();
    let (containers, translated) = (rows.len(), rows.iter().filter(|r| r.error.is_empty()).count());
    let file = o.out.join("index.tsv");
    std::fs::write(&file, index(rows)).with_context(|| format!("writing {}", file.display()))?;
    println!(
        "containers   {containers} ({translated} translated, {} not), written to {}",
        containers - translated,
        o.out.display()
    );
    println!("index        {}", file.display());
    if !missing.is_empty() {
        bail!("no container of hash {} under the paths given", missing.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Row, index, wanted};

    /// A hash is taken as the log writes it whatever its case, and a word
    /// that is no hash is refused instead of matching nothing.
    #[test]
    fn hashes_are_the_logs_sixteen_hex_digits() {
        let got = wanted(&[" 89A622617919C92A ".to_owned(), "9b330a4c15bc3e97".to_owned()]).unwrap();
        assert!(got.contains("89a622617919c92a") && got.contains("9b330a4c15bc3e97") && got.len() == 2);
        for bad in ["89a622617919c92", "89a622617919c92a0", "mesh89a622617919", "89a622617919c92g"] {
            assert!(wanted(&[bad.to_owned()]).is_err(), "{bad} taken as a hash");
        }
        assert!(wanted(&[]).unwrap().is_empty());
    }

    /// The index has a line per container in the hashes' order whatever
    /// order the threads finished in, and one that did not translate keeps
    /// its line, with why.
    #[test]
    fn the_index_is_by_hash_and_keeps_what_did_not_translate() {
        let row = |hash: &str, stage, dxil, error: &str| Row {
            hash: hash.to_owned(),
            stage,
            container: 100,
            dxil,
            error: error.to_owned(),
        };
        let text = index(vec![row("b", "mesh", 7, ""), row("a", "", 0, "not supported"), row("c", "pixel", 9, "")]);
        assert_eq!(
            text,
            "hash\tstage\tcontainer_bytes\tdxil_bytes\terror\n\
             a\t-\t100\t0\tnot supported\n\
             b\tmesh\t100\t7\t\n\
             c\tpixel\t100\t9\t\n"
        );
    }
}
