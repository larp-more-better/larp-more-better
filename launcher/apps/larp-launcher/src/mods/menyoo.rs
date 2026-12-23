//! Menyoo DX12: install, update, change type, roll back and uninstall.
//!
//! The launcher downloads the complete release package, checks its SHA-256 and copies the files to
//! the places Menyoo's own installer uses: its DLL and `menyooStuff\` in `bin\`. It runs no script.

use super::{
    MenyooKind, MenyooReleaseInfo, MenyooResult, MenyooStatus, bin_dir, ensure_mods_dirs,
    move_no_replace, pe, remove_path_safe, safe_rel_path, sha256_file_hex, vise::parse_sha256sums,
};
use crate::{
    atomic, clean, inside, no_link,
    updater::{HttpClient, compare_versions},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs,
    io::{Cursor, Read, Seek},
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
};

const REPO: &str = "joeplenty/menyoo-dx12";
const LATEST_API: &str = "https://api.github.com/repos/joeplenty/menyoo-dx12/releases/latest";
const LATEST_HTML: &str = "https://github.com/joeplenty/menyoo-dx12/releases/latest";
const MAX_ZIP_BYTES: usize = 400 << 20;
const MAX_EXTRACTED_BYTES: u64 = 1 << 30;
const MAX_ENTRIES: usize = 20_000;
const MAX_DLL_BYTES: u64 = 32 << 20;
const KEPT_VERSIONS: usize = 3;
const HISTORY: &str = "mods/.versions/menyoo";
const CHAOS_PACK: &str = "menyooStuff/plugins/menyoo_chaos_pack.dll";
const CHAOS_ADDON: &str = "addons/menyoo_chaos_pack.dll";
/// Each name Menyoo's DLL can have in `bin\`, with the marker its installer leaves for that name.
const DLLS: &[(&str, &str)] = &[
    ("dxgi.dll", ".menyoo_dxgi_installed"),
    ("version.dll", ".menyoo_version_installed"),
    ("mods/MenyooDX12.dll", ".menyoo_mods_installed"),
];
const FOLDERS: &[&str] = &[
    "Outfits",
    "Vehicles",
    "Loadouts",
    "Spooner",
    "Maps",
    "Sounds",
    "Fonts",
    "Headers",
    "Previews",
    "Captures",
    "plugins",
    "languages",
    "scripts",
];
/// Files a release replaces. Settings, saves, outfits and key binds are never in this list.
const PROGRAM_FILES: &[&str] = &[
    "menyooStuff/.menyoo_dxgi_installed",
    "menyooStuff/.menyoo_version_installed",
    "menyooStuff/.menyoo_mods_installed",
    "menyooStuff/install.ps1",
    "menyooStuff/install_mode.txt",
    "menyooStuff/install_proxy.txt",
    "menyooStuff/version.txt",
    "menyooStuff/rvas.json",
    "menyooStuff/rvas.example.json",
    "menyooStuff/names.json",
    "menyooStuff/names.example.json",
    "menyooStuff/keybinds.example.ini",
    "menyooStuff/menyooConfig.example.ini",
    CHAOS_PACK,
    "Update-Menyoo.cmd",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub kind: MenyooKind,
    pub chaos_pack: bool,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: String,
    files: Vec<String>,
}

/// True if this DLL is Menyoo's, whatever its file name.
pub fn is_menyoo_dll(path: &Path) -> bool {
    static MARKER: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(r"MenyooDX12ProxyMarker|menyoo_proxy\.log|menyoo_dx12_proxy")
            .unwrap()
    });
    let read = || -> Result<Vec<u8>> {
        clean(path)?;
        let file = fs::File::open(path)?;
        ensure!(file.metadata()?.len() <= MAX_DLL_BYTES);
        let mut bytes = Vec::new();
        file.take(MAX_DLL_BYTES).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().is_ok_and(|b| b.starts_with(b"MZ") && MARKER.is_match(&b))
}

/// The installed DLL (relative to `bin\`) and whether it is switched on.
fn installed_dll(bin: &Path) -> Option<(&'static str, bool)> {
    DLLS.iter().find_map(|&(rel, _)| {
        if is_menyoo_dll(&bin.join(rel)) {
            Some((rel, true))
        } else {
            is_menyoo_dll(&bin.join(off_name(rel))).then_some((rel, false))
        }
    })
}

fn off_name(rel: &str) -> String {
    format!("{rel}.disabled")
}

fn stuff_text(bin: &Path, name: &str) -> Option<String> {
    let text = fs::read_to_string(bin.join("menyooStuff").join(name)).ok()?;
    let text = text.trim_start_matches('\u{feff}').trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub fn status(root: &Path) -> MenyooStatus {
    let bin = bin_dir(root);
    let Some((_, enabled)) = installed_dll(&bin) else {
        return MenyooStatus::default();
    };
    MenyooStatus {
        installed: true,
        enabled,
        version: stuff_text(&bin, "version.txt")
            .map(|v| v.trim_start_matches(['v', 'V']).to_string())
            .unwrap_or_default(),
        kind: stuff_text(&bin, "install_mode.txt").and_then(|m| MenyooKind::from_mode(&m)),
        chaos_pack: bin.join(CHAOS_PACK).is_file(),
        open_key: open_key(&stuff_text(&bin, "menyooConfig.ini").unwrap_or_default()),
    }
}

/// `open_key` is a key name or a Windows key number; Menyoo's default is F7.
fn open_key(config: &str) -> String {
    let value = config
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "open_key")
        .map_or("", |(_, value)| {
            value.split(';').next().unwrap_or("").trim()
        });
    match value.parse::<u32>() {
        Ok(vk @ 112..=135) => format!("F{}", vk - 111),
        Ok(45) => "Insert".into(),
        Ok(vk) => format!("key {vk}"),
        Err(_) if value.is_empty() => "F7".into(),
        Err(_) if value.eq_ignore_ascii_case("insert") => "Insert".into(),
        Err(_) => value.to_string(),
    }
}

/// Only a higher version is an update; the same or an older one is not.
pub fn is_newer(latest: &str, installed: &str) -> bool {
    installed.is_empty() || compare_versions(latest, installed) == Some(Ordering::Greater)
}

fn valid_tag(tag: &str) -> bool {
    static TAG: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^v?[0-9]+\.[0-9]+\.[0-9]+$").unwrap());
    TAG.is_match(tag)
}

/// The files of a release have fixed names, so its tag is enough to find them.
fn release(tag: &str) -> Result<MenyooReleaseInfo> {
    ensure!(valid_tag(tag), "Unexpected Menyoo version '{tag}'");
    let version = tag.trim_start_matches('v').to_string();
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let asset_name = format!("Menyoo-DX12-v{version}-Windows-x64.zip");
    Ok(MenyooReleaseInfo {
        asset_url: format!("{base}/{asset_name}"),
        checksums_url: format!("{base}/SHA256SUMS.txt"),
        version,
        asset_name,
        asset_sha256: None,
    })
}

fn parse_release_json(bytes: &[u8]) -> Result<MenyooReleaseInfo> {
    let v: Value = serde_json::from_slice(bytes).context("Invalid Menyoo release JSON")?;
    let mut info = release(v["tag_name"].as_str().unwrap_or("").trim())?;
    let package = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str() == Some(&info.asset_name))
        .with_context(|| format!("Menyoo's release has no {}", info.asset_name))?;
    info.asset_sha256 = package["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    Ok(info)
}

/// The release page still names the tag when the API is rate limited.
fn parse_release_html(html: &str) -> Result<MenyooReleaseInfo> {
    static LINK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"/joeplenty/menyoo-dx12/releases/tag/(v?[0-9]+\.[0-9]+\.[0-9]+)\b")
            .unwrap()
    });
    let found = LINK
        .captures(html)
        .context("Could not find the latest Menyoo version on its release page")?;
    release(&found[1])
}

pub fn check_latest(client: &dyn HttpClient) -> Result<MenyooReleaseInfo> {
    let accept = [("Accept", "application/vnd.github+json")];
    client
        .get_bytes_with_headers(LATEST_API, 2 << 20, &accept)
        .and_then(|b| parse_release_json(&b))
        .or_else(|api_err| {
            let html = client
                .get_bytes_with_headers(LATEST_HTML, 4 << 20, &[("Accept", "text/html")])
                .with_context(|| {
                    format!("Could not reach Menyoo's GitHub releases ({api_err:#})")
                })?;
            parse_release_html(&String::from_utf8_lossy(&html))
        })
}

/// Download the latest release (`version: None`) or one exact version, and install it.
pub fn install_online(
    root: &Path,
    version: Option<&str>,
    choice: Choice,
    client: &dyn HttpClient,
    progress: &AtomicUsize,
) -> Result<MenyooResult> {
    let info = match version {
        Some(v) => release(&format!("v{v}"))?,
        None => check_latest(client)?,
    };
    progress.store(5, AtomicOrdering::Relaxed);
    let expected = match &info.asset_sha256 {
        Some(sha) => sha.clone(),
        None => {
            let sums = client
                .get_bytes(&info.checksums_url, 512 << 10)
                .context("Could not download Menyoo's checksum list; nothing was installed")?;
            let sums = std::str::from_utf8(&sums).context("Menyoo's checksum list is not text")?;
            parse_sha256sums(sums)?
                .remove(&info.asset_name)
                .with_context(|| {
                    format!(
                        "Menyoo lists no SHA-256 for {}; nothing was installed",
                        info.asset_name
                    )
                })?
        }
    };
    let zip = client
        .get_bytes_with_progress(&info.asset_url, MAX_ZIP_BYTES, &[], &mut |done, total| {
            if let Some(total) = total.filter(|t| *t > 0) {
                let part = (done.min(total) * 80 / total) as usize;
                progress.store(5 + part, AtomicOrdering::Relaxed);
            }
        })
        .with_context(|| format!("Failed to download {}", info.asset_name))?;
    ensure!(
        format!("{:x}", Sha256::digest(&zip)) == expected,
        "Menyoo's download does not match its SHA-256; nothing was installed"
    );
    let result = install_package(root, Cursor::new(zip), choice, Some(&info.version))?;
    progress.store(100, AtomicOrdering::Relaxed);
    Ok(result)
}

pub fn install_zip(root: &Path, zip: &Path, choice: Choice) -> Result<MenyooResult> {
    clean(zip)?;
    install_package(root, fs::File::open(zip)?, choice, None)
}

/// A complete Menyoo package has both its installer and its DLL; GitHub's source ZIP has no DLL.
pub fn is_menyoo_zip(path: &Path) -> bool {
    let Some(archive) = fs::File::open(path)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
    else {
        return false;
    };
    let has = |want: &str| {
        archive
            .file_names()
            .any(|n| n == want || n.split_once('/').is_some_and(|(_, inner)| inner == want))
    };
    has("scripts/install.ps1") && has("dxgi.dll")
}

fn extract(source: impl Read + Seek, stage: &Path) -> Result<PathBuf> {
    let mut archive =
        zip::ZipArchive::new(source).context("Could not open the Menyoo package as a .zip")?;
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "Menyoo package has too many files"
    );
    let mut total = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        ensure!(
            entry.unix_mode().is_none_or(|m| m & 0o170000 != 0o120000),
            "Refusing a link inside the Menyoo package"
        );
        if !entry.is_file() {
            continue;
        }
        let raw = entry
            .enclosed_name()
            .context("Unsafe path in the Menyoo package")?;
        let rel = safe_rel_path(&raw)?;
        let size = entry.size();
        total = total.saturating_add(size);
        ensure!(total <= MAX_EXTRACTED_BYTES, "Menyoo package is too large");
        let dst = stage.join(rel);
        fs::create_dir_all(dst.parent().context("Missing parent folder")?)?;
        let mut out = fs::File::create_new(&dst)?;
        let copied = std::io::copy(&mut (&mut entry).take(size + 1), &mut out)?;
        ensure!(copied == size, "Damaged file inside the Menyoo package");
    }
    let complete =
        |dir: &Path| dir.join("scripts/install.ps1").is_file() && dir.join("dxgi.dll").is_file();
    if complete(stage) {
        return Ok(stage.to_path_buf());
    }
    fs::read_dir(stage)?
        .flatten()
        .map(|e| e.path())
        .find(|p| complete(p))
        .context("Not a complete Menyoo package; choose Menyoo-DX12-v…-Windows-x64.zip")
}

/// The DLL of one type under one name. An official package that lacks it is refused, because the
/// only other DLL in the package is the one with everything in it.
fn package_dll(package: &Path, rel: &str, kind: MenyooKind, official: bool) -> Result<PathBuf> {
    let leaf = rel.rsplit('/').next().unwrap_or(rel);
    let own = package.join("bins").join(kind.mode()).join(leaf);
    if own.is_file() {
        return Ok(own);
    }
    let combined = package.join("dxgi.dll");
    ensure!(
        leaf == "dxgi.dll"
            && (kind == MenyooKind::Both || (kind == MenyooKind::Trainer && !official)),
        "This Menyoo package has no {leaf} for {}; nothing was installed",
        kind.label()
    );
    Ok(combined)
}

fn package_version(package: &Path) -> Option<String> {
    static VERSION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"\$SCRIPT_VERSION\s*=\s*"v?([0-9]+\.[0-9]+\.[0-9]+)""#).unwrap()
    });
    let script = fs::read(package.join("scripts/install.ps1")).ok()?;
    let script = String::from_utf8_lossy(&script);
    Some(VERSION.captures(&script)?[1].to_string())
}

fn install_package(
    root: &Path,
    source: impl Read + Seek,
    choice: Choice,
    official: Option<&str>,
) -> Result<MenyooResult> {
    let stage = tempfile::Builder::new()
        .prefix(".staging-menyoo-")
        .tempdir_in(root)?;
    let package = extract(source, stage.path())?;
    let version = match official {
        Some(v) => v.to_string(),
        None => package_version(&package).context("Could not read the package's Menyoo version")?,
    };
    let bin = inside(root, Path::new("bin"))?;
    no_link(&bin)?;
    let before = installed_dll(&bin);
    let (rel, enabled) = before.unwrap_or(("dxgi.dll", true));
    let new_dll = package_dll(&package, rel, choice.kind, official.is_some())?;
    pe::validate_x64_dll(&new_dll)?;
    ensure!(
        is_menyoo_dll(&new_dll),
        "The DLL in this package is not Menyoo"
    );
    let live = inside(&bin, Path::new(rel))?;
    let target = if enabled {
        live.clone()
    } else {
        inside(&bin, Path::new(&off_name(rel)))?
    };
    ensure!(
        !live.exists() || is_menyoo_dll(&live),
        "bin\\{rel} belongs to another mod; use Menyoo's own Install-Menyoo.cmd to run both"
    );

    ensure!(
        !choice.chaos_pack || package.join(CHAOS_ADDON).is_file(),
        "This package has no Chaos & Fun Pack; nothing was installed"
    );

    let saved = snapshot(root, &bin)?;
    let copied = place_files(&package, &bin, rel, &version, choice)
        .and_then(|()| atomic(&target, &fs::read(&new_dll)?));
    if let Err(e) = copied {
        if let Some(dir) = &saved {
            restore(&bin, dir).context("Could not put the previous Menyoo back")?;
            remove_path_safe(dir)?;
        }
        return Err(e.context("Menyoo was not installed"));
    }
    prune(root)?;
    Ok(MenyooResult {
        version,
        kind: choice.kind,
        enabled,
    })
}

/// Everything except the DLL, by the rules of Menyoo's installer: its own files are renewed, data
/// files only by richer ones, and anything the user made or changed stays.
fn place_files(package: &Path, bin: &Path, dll: &str, version: &str, choice: Choice) -> Result<()> {
    let stuff = inside(bin, Path::new("menyooStuff"))?;
    for dir in FOLDERS {
        fs::create_dir_all(stuff.join(dir))?;
    }
    no_link(&stuff)?;
    let find = |name: &str| {
        ["config", "menyooStuff"]
            .iter()
            .map(|dir| package.join(dir).join(name))
            .find(|p| p.exists())
    };
    for name in [
        "menyooConfig.example.ini",
        "keybinds.example.ini",
        "rvas.example.json",
        "names.example.json",
    ] {
        if let Some(src) = find(name) {
            put(&src, &stuff.join(name))?;
        }
    }
    let config = stuff.join("menyooConfig.ini");
    if let Some(src) = find("menyooConfig.example.ini").filter(|_| !config.exists()) {
        put(&src, &config)?;
    }
    for (name, richness) in [
        ("rvas.json", rva_richness as fn(&Value) -> (u64, usize)),
        ("names.json", name_richness),
    ] {
        if let Some(src) = find(name) {
            put_richer(
                &src,
                &stuff.join(name),
                &with_suffix(&stuff.join(name)),
                richness,
            )?;
        }
    }
    if let Some(languages) = find("languages") {
        for src in files_in(&languages)? {
            let name = src.file_name().context("Missing file name")?;
            let dst = stuff.join("languages").join(name);
            if src.extension().is_some_and(|e| e == "json") {
                let backup = stuff.join("languages/.backup").join(name);
                put_richer(&src, &dst, &backup, |v| (0, entries(&v["strings"])))?;
            } else {
                put(&src, &dst)?;
            }
        }
    }
    for dir in ["scripts", "plugins", "Headers", "Previews", "Cards"] {
        if let Some(src) = find(dir) {
            put_missing(&src, &stuff.join(dir))?;
        }
    }

    let chaos = inside(bin, Path::new(CHAOS_PACK))?;
    if choice.chaos_pack && choice.kind != MenyooKind::Online {
        put(&package.join(CHAOS_ADDON), &chaos)?;
    } else {
        remove_path_safe(&chaos)?;
    }

    put(
        &package.join("scripts/install.ps1"),
        &stuff.join("install.ps1"),
    )?;
    let updater = package.join("scripts/Update-Menyoo.cmd");
    if updater.is_file() {
        put(&updater, &bin.join("Update-Menyoo.cmd"))?;
    }
    for &(rel, marker) in DLLS {
        let marker = stuff.join(marker);
        if rel == dll {
            atomic(&marker, b"menyoo-dx12-proxy\r\n")?;
        } else {
            remove_path_safe(&marker)?;
        }
    }
    for (name, text) in [
        ("install_proxy.txt", dll.replace('/', "\\")),
        ("install_mode.txt", choice.kind.mode().to_string()),
        ("version.txt", format!("v{version}")),
    ] {
        atomic(&stuff.join(name), format!("{text}\r\n").as_bytes())?;
    }
    Ok(())
}

fn put(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
        no_link(parent)?;
    }
    atomic(dst, &fs::read(src)?)
}

fn with_suffix(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    name.into()
}

fn files_in(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect())
}

fn put_missing(src: &Path, dst: &Path) -> Result<()> {
    for entry in fs::read_dir(src)?.flatten() {
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        if from.is_dir() {
            put_missing(&from, &to)?;
        } else if !to.exists() || entry.file_name() == "README.txt" {
            put(&from, &to)?;
        }
    }
    Ok(())
}

/// Replace a data file only by one with more in it, and keep a copy of the old one.
fn put_richer(
    src: &Path,
    dst: &Path,
    backup: &Path,
    richness: impl Fn(&Value) -> (u64, usize),
) -> Result<()> {
    let read = |path: &Path| -> Option<(u64, usize)> {
        let text = fs::read_to_string(path).ok()?;
        let json = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        Some(richness(&json))
    };
    if !dst.exists() {
        return put(src, dst);
    }
    let (new, old) = (read(src).unwrap_or_default(), read(dst).unwrap_or_default());
    if new.0 > old.0 || new.1 > old.1 {
        put(dst, backup)?;
        put(src, dst)?;
    }
    Ok(())
}

fn is_zero(text: &str) -> bool {
    let digits = text.trim().trim_start_matches("0x");
    digits.bytes().all(|b| b == b'0')
}

fn entries(v: &Value) -> usize {
    match v {
        Value::Object(map) => map.keys().filter(|k| !is_zero(k)).count(),
        Value::Array(list) => list.len(),
        _ => 0,
    }
}

fn rva_richness(v: &Value) -> (u64, usize) {
    let filled = ["globals", "offsets", "hooks", "functions"]
        .iter()
        .filter_map(|section| v[section].as_object())
        .flat_map(|section| section.values())
        .filter(|value| match value {
            Value::String(s) => !is_zero(s),
            Value::Null => false,
            other => other.as_u64() != Some(0),
        })
        .count();
    let schema = if filled == 0 {
        None
    } else {
        v["schema_version"].as_u64()
    };
    (
        schema.unwrap_or(0),
        filled + entries(&v["builtin_cheat_vehicles"]),
    )
}

fn name_richness(v: &Value) -> (u64, usize) {
    let sections = v.as_object().into_iter().flat_map(|m| m.values());
    (0, sections.map(entries).sum())
}

pub fn toggle(root: &Path, on: bool) -> Result<bool> {
    let bin = inside(root, Path::new("bin"))?;
    let (rel, current) = installed_dll(&bin).context("Menyoo is not installed")?;
    if current != on {
        let live = inside(&bin, Path::new(rel))?;
        let off = inside(&bin, Path::new(&off_name(rel)))?;
        let (from, to) = if on { (off, live) } else { (live, off) };
        move_no_replace(&from, &to)?;
    }
    Ok(on)
}

/// Take Menyoo out of `bin\`. Its whole `menyooStuff` folder, with settings and saves, is moved to
/// `bin\Menyoo-Backup-<time>`, and a DLL of another mod that Menyoo had chained gets its name back.
pub fn uninstall(root: &Path) -> Result<PathBuf> {
    let bin = inside(root, Path::new("bin"))?;
    ensure!(installed_dll(&bin).is_some(), "Menyoo is not installed");
    snapshot(root, &bin)?;
    prune(root)?;
    remove_dlls(&bin)?;
    let stuff = bin.join("menyooStuff");
    for (marker, chained) in [
        (".menyoo_chained_from_thirdparty_dxgi", "dxgi_chain.dll"),
        (".menyoo_renamed_optiscaler_from_dxgi", "OptiScaler.dll"),
    ] {
        let (chained, live) = (bin.join(chained), bin.join("dxgi.dll"));
        if stuff.join(marker).is_file() && chained.is_file() && !live.exists() {
            move_no_replace(&chained, &live)?;
        }
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let backup = bin.join(format!("Menyoo-Backup-{now}"));
    if stuff.exists() {
        move_no_replace(&stuff, &backup)?;
    }
    for name in ["Update-Menyoo.cmd", "Uninstall-Menyoo.cmd"] {
        remove_path_safe(&bin.join(name))?;
    }
    Ok(backup)
}

fn remove_dlls(bin: &Path) -> Result<()> {
    while let Some((rel, on)) = installed_dll(bin) {
        let name = if on { rel.to_string() } else { off_name(rel) };
        remove_path_safe(&bin.join(name))?;
    }
    Ok(())
}

fn history(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<_> = fs::read_dir(root.join(HISTORY))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("snapshot.json").is_file())
        .collect();
    dirs.sort();
    dirs
}

fn read_snapshot(dir: &Path) -> Result<Snapshot> {
    let path = dir.join("snapshot.json");
    clean(&path)?;
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Copy the installed program files to `mods\.versions\menyoo\<number>`.
fn snapshot(root: &Path, bin: &Path) -> Result<Option<PathBuf>> {
    let Some((dll, on)) = installed_dll(bin) else {
        return Ok(None);
    };
    ensure_mods_dirs(root)?;
    let parent = inside(root, Path::new(HISTORY))?;
    fs::create_dir_all(&parent)?;
    no_link(&parent)?;
    let tmp = tempfile::Builder::new()
        .prefix(".saving-")
        .tempdir_in(&parent)?;
    let source = if on { dll.to_string() } else { off_name(dll) };
    copy_checked(&bin.join(source), &tmp.path().join(dll))?;
    let mut files = vec![dll.to_string()];
    let languages = fs::read_dir(bin.join("menyooStuff/languages"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| format!("menyooStuff/languages/{}", e.file_name().to_string_lossy()));
    for rel in PROGRAM_FILES.iter().map(|s| s.to_string()).chain(languages) {
        let src = bin.join(&rel);
        if src.is_file() {
            copy_checked(&src, &tmp.path().join(&rel))?;
            files.push(rel);
        }
    }
    let meta = Snapshot {
        version: status(root).version,
        files,
    };
    atomic(
        &tmp.path().join("snapshot.json"),
        &serde_json::to_vec_pretty(&meta)?,
    )?;
    let number = history(root)
        .last()
        .and_then(|p| p.file_name()?.to_str()?.parse::<u32>().ok())
        .map_or(1, |n| n + 1);
    let dir = parent.join(format!("{number:06}"));
    fs::rename(tmp.keep(), &dir)?;
    Ok(Some(dir))
}

fn copy_checked(src: &Path, dst: &Path) -> Result<()> {
    no_link(src)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst)?;
    ensure!(
        sha256_file_hex(src)? == sha256_file_hex(dst)?,
        "Could not copy {}",
        src.display()
    );
    Ok(())
}

fn prune(root: &Path) -> Result<()> {
    let dirs = history(root);
    for old in &dirs[..dirs.len().saturating_sub(KEPT_VERSIONS)] {
        remove_path_safe(old)?;
    }
    Ok(())
}

/// Put a snapshot's files back, and take away the program files it did not have.
fn restore(bin: &Path, dir: &Path) -> Result<String> {
    let meta = read_snapshot(dir)?;
    let mut files = Vec::new();
    for rel in &meta.files {
        let rel_path = safe_rel_path(Path::new(rel))?;
        let data = fs::read(dir.join(&rel_path)).context("The saved Menyoo is incomplete")?;
        files.push((rel_path, data));
    }
    let dll = DLLS
        .iter()
        .map(|&(rel, _)| rel)
        .find(|rel| meta.files.iter().any(|f| f == rel))
        .context("The saved Menyoo has no DLL")?;
    let live = bin.join(dll);
    ensure!(
        !live.exists() || is_menyoo_dll(&live),
        "bin\\{dll} belongs to another mod; Menyoo was not put back"
    );
    let off = installed_dll(bin).is_some_and(|(_, on)| !on);
    remove_dlls(bin)?;
    for rel in PROGRAM_FILES {
        if !meta.files.iter().any(|f| f == rel) {
            remove_path_safe(&bin.join(rel))?;
        }
    }
    for (rel, data) in files {
        let rel = if off && rel == Path::new(dll) {
            PathBuf::from(off_name(dll))
        } else {
            rel
        };
        let dst = inside(bin, &rel)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
            no_link(parent)?;
        }
        atomic(&dst, &data)?;
    }
    Ok(meta.version)
}

/// The version that `rollback` would put back.
pub fn rollback_available(root: &Path) -> Option<String> {
    Some(read_snapshot(history(root).last()?).ok()?.version)
}

pub fn rollback(root: &Path) -> Result<String> {
    let dir = history(root)
        .pop()
        .context("No previous Menyoo version is saved")?;
    let version = restore(&inside(root, Path::new("bin"))?, &dir)?;
    remove_path_safe(&dir)?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::{super::inventory, *};
    use std::{collections::BTreeMap, io::Write};

    struct Web(BTreeMap<String, Vec<u8>>);
    impl HttpClient for Web {
        fn get_bytes(&self, url: &str, _max: usize) -> Result<Vec<u8>> {
            self.0
                .get(url)
                .cloned()
                .with_context(|| format!("404 {url}"))
        }
    }

    fn dll(tag: &str) -> Vec<u8> {
        pe::synthetic_pe(
            0x8664,
            true,
            format!("MenyooDX12ProxyMarker {tag}").as_bytes(),
        )
    }

    /// Laid out like `package-release.ps1` lays out the complete package.
    fn package(version: &str, skip: &str) -> Vec<u8> {
        let script = format!("$SCRIPT_VERSION = \"v{version}\"");
        let rvas = r#"{"schema_version": 60, "globals": {"a": "0x10", "b": "0x20"}}"#;
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("dxgi.dll", dll(&format!("both {version}"))),
            ("bins/trainer/dxgi.dll", dll(&format!("trainer {version}"))),
            ("bins/online/dxgi.dll", dll(&format!("online {version}"))),
            ("bins/trainer/version.dll", dll("trainer as version.dll")),
            (CHAOS_ADDON, dll("chaos")),
            ("scripts/install.ps1", script.into_bytes()),
            ("scripts/Update-Menyoo.cmd", b"updater".to_vec()),
            (
                "config/menyooConfig.example.ini",
                b"open_key = 118".to_vec(),
            ),
            ("config/rvas.example.json", b"{}".to_vec()),
            ("menyooStuff/rvas.json", rvas.into()),
            (
                "config/languages/tr-TR.json",
                br#"{"strings":{"a":"1","b":"2"}}"#.to_vec(),
            ),
            ("config/languages/README.txt", b"readme".to_vec()),
            ("config/scripts/demo.ms", b"demo".to_vec()),
        ];
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files.iter().filter(|(name, _)| *name != skip) {
            let path = format!("Menyoo-DX12-v{version}-Windows-x64/{name}");
            zip.start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn publish(web: &mut Web, version: &str, zip: Vec<u8>) {
        let info = release(&format!("v{version}")).unwrap();
        let json = format!(
            r#"{{"tag_name":"v{version}","assets":[
                {{"name":"Menyoo-Online-v{version}-Windows-x64.zip"}},
                {{"name":"{}"}}]}}"#,
            info.asset_name
        );
        let sums = format!("{:x}  {}\n", Sha256::digest(&zip), info.asset_name);
        web.0.insert(LATEST_API.into(), json.into_bytes());
        web.0.insert(info.checksums_url, sums.into_bytes());
        web.0.insert(info.asset_url, zip);
    }

    const TRAINER: Choice = Choice {
        kind: MenyooKind::Trainer,
        chaos_pack: false,
    };

    fn setup() -> Result<(tempfile::TempDir, Web, AtomicUsize)> {
        let d = tempfile::tempdir()?;
        fs::create_dir(d.path().join("bin"))?;
        let mut web = Web(BTreeMap::new());
        publish(&mut web, "4.3.2", package("4.3.2", ""));
        Ok((d, web, AtomicUsize::new(0)))
    }

    #[test]
    fn install_update_change_type_and_roll_back() -> Result<()> {
        let (d, mut web, p) = setup()?;
        let (root, bin) = (d.path(), d.path().join("bin"));
        let stuff = bin.join("menyooStuff");
        let read = |rel: &str| fs::read_to_string(bin.join(rel)).unwrap();
        let live = || fs::read(bin.join("dxgi.dll")).unwrap();

        install_online(root, None, TRAINER, &web, &p)?;
        assert_eq!(live(), dll("trainer 4.3.2"));
        assert_eq!(read("menyooStuff/install_mode.txt").trim(), "trainer");
        assert_eq!(read("menyooStuff/install_proxy.txt").trim(), "dxgi.dll");
        assert_eq!(read("menyooStuff/version.txt").trim(), "v4.3.2");
        assert!(stuff.join(".menyoo_dxgi_installed").is_file());
        assert!(stuff.join("Outfits").is_dir() && !bin.join(CHAOS_PACK).exists());
        assert_eq!(rollback_available(root), None);

        // What the user has made or changed is still there after an update.
        fs::write(stuff.join("menyooConfig.ini"), "open_key = 45")?;
        fs::write(stuff.join("Outfits/mine.json"), "mine")?;
        fs::write(stuff.join("scripts/demo.ms"), "my demo")?;
        let translated = r#"{"strings":{"a":"x","b":"y","c":"z"}}"#;
        fs::write(stuff.join("languages/tr-TR.json"), translated)?;
        fs::write(bin.join("dxgi.dll"), dll("custom"))?;
        publish(&mut web, "4.3.10", package("4.3.10", ""));
        assert!(is_newer(
            &check_latest(&web)?.version,
            &status(root).version
        ));
        install_online(root, None, TRAINER, &web, &p)?;
        assert_eq!(live(), dll("trainer 4.3.10"));
        assert!(!is_newer("4.3.10", &status(root).version));
        assert!(!is_newer("4.3.2", &status(root).version));
        assert_eq!(status(root).open_key, "Insert");
        assert_eq!(read("menyooStuff/Outfits/mine.json"), "mine");
        assert_eq!(read("menyooStuff/scripts/demo.ms"), "my demo");
        assert_eq!(read("menyooStuff/languages/tr-TR.json"), translated);

        // Changing the type keeps the version and the off switch.
        toggle(root, false)?;
        publish(&mut web, "4.4.0", package("4.4.0", ""));
        let both = Choice {
            kind: MenyooKind::Both,
            chaos_pack: true,
        };
        let r = install_online(root, Some("4.3.10"), both, &web, &p)?;
        assert_eq!((r.version.as_str(), r.enabled), ("4.3.10", false));
        assert!(!bin.join("dxgi.dll").exists() && bin.join(CHAOS_PACK).is_file());
        assert_eq!(status(root).kind, Some(MenyooKind::Both));
        toggle(root, true)?;
        assert_eq!(live(), dll("both 4.3.10"));
        let online = Choice {
            kind: MenyooKind::Online,
            chaos_pack: false,
        };
        install_online(root, Some("4.3.10"), online, &web, &p)?;
        assert_eq!(live(), dll("online 4.3.10"));
        assert!(!bin.join(CHAOS_PACK).exists());

        assert_eq!(rollback(root)?, "4.3.10");
        assert!(live() == dll("both 4.3.10") && bin.join(CHAOS_PACK).is_file());
        rollback(root)?;
        assert!(live() == dll("trainer 4.3.10") && !bin.join(CHAOS_PACK).exists());
        assert_eq!(rollback(root)?, "4.3.2");
        assert_eq!(live(), dll("custom"));
        assert_eq!(status(root).kind, Some(MenyooKind::Trainer));
        assert_eq!(read("menyooStuff/menyooConfig.ini"), "open_key = 45");
        assert!(rollback(root).is_err());
        assert_eq!(fs::read_dir(root)?.count(), 2, "staging left behind");
        Ok(())
    }

    #[test]
    fn nothing_unchecked_or_incomplete_is_installed() -> Result<()> {
        let (d, mut web, p) = setup()?;
        let root = d.path();
        let info = release("v4.3.2")?;
        let sums = web.0.remove(&info.checksums_url).unwrap();
        assert!(install_online(root, None, TRAINER, &web, &p).is_err());
        web.0.insert(info.checksums_url.clone(), sums.clone());
        web.0.insert(info.asset_url, package("4.3.3", ""));
        assert!(install_online(root, None, TRAINER, &web, &p).is_err());

        let online = Choice {
            kind: MenyooKind::Online,
            chaos_pack: false,
        };
        publish(&mut web, "4.3.2", package("4.3.2", "bins/online/dxgi.dll"));
        assert!(install_online(root, None, online, &web, &p).is_err());
        let zip = root.join("source.zip");
        fs::write(&zip, package("4.3.2", "dxgi.dll"))?;
        assert!(!is_menyoo_zip(&zip) && install_zip(root, &zip, TRAINER).is_err());
        assert_eq!(fs::read_dir(root.join("bin"))?.count(), 0);

        // Another mod's DLL is never replaced.
        publish(&mut web, "4.3.2", package("4.3.2", ""));
        let other = pe::synthetic_reshade_dll();
        fs::write(root.join("bin/dxgi.dll"), &other)?;
        assert!(install_online(root, None, TRAINER, &web, &p).is_err());
        assert_eq!(fs::read(root.join("bin/dxgi.dll"))?, other);
        assert!(!status(root).installed);
        Ok(())
    }

    #[test]
    fn a_failed_update_leaves_the_old_version() -> Result<()> {
        let (d, web, p) = setup()?;
        let (root, bin) = (d.path(), d.path().join("bin"));
        install_online(root, None, TRAINER, &web, &p)?;
        // A folder where a file has to go stops the copy half way.
        fs::remove_file(bin.join("Update-Menyoo.cmd"))?;
        fs::create_dir_all(bin.join("Update-Menyoo.cmd/x"))?;
        let zip = root.join("m.zip");
        fs::write(&zip, package("4.5.0", ""))?;
        assert!(is_menyoo_zip(&zip) && install_zip(root, &zip, TRAINER).is_err());
        assert_eq!(status(root).version, "4.3.2");
        assert_eq!(fs::read(bin.join("dxgi.dll"))?, dll("trainer 4.3.2"));
        assert_eq!(rollback_available(root), None);
        Ok(())
    }

    #[test]
    fn uninstall_keeps_settings_and_list_shows_the_name() -> Result<()> {
        let (d, web, p) = setup()?;
        let (root, bin) = (d.path(), d.path().join("bin"));
        install_online(root, None, TRAINER, &web, &p)?;
        let inv = inventory::scan(root, &Default::default(), None);
        assert_eq!(inv.mods[0].title(), inventory::MENYOO);
        assert_eq!(inv.mods[0].name, "dxgi.dll");
        assert!(inv.conflicts.is_empty(), "Menyoo needs no VISE");
        assert!(inventory::remove_mod(root, &inv.mods[0]).is_err());
        assert!(!inventory::toggle_mod(root, &inv.mods[0])?);
        assert!(status(root).installed && !status(root).enabled);

        fs::write(bin.join("menyooStuff/Outfits/mine.json"), "mine")?;
        let backup = uninstall(root)?;
        assert_eq!(
            fs::read_to_string(backup.join("Outfits/mine.json"))?,
            "mine"
        );
        assert_eq!(fs::read_dir(&bin)?.count(), 1);
        assert!(!status(root).installed);
        assert_eq!(rollback_available(root).as_deref(), Some("4.3.2"));
        rollback(root)?;
        assert!(status(root).installed);
        Ok(())
    }

    #[test]
    fn release_page_is_enough_when_the_api_is_limited() -> Result<()> {
        let (_d, mut web, _) = setup()?;
        web.0.remove(LATEST_API);
        assert!(check_latest(&web).is_err());
        let page = r#"<a href="/joeplenty/menyoo-dx12/releases/tag/v4.3.2">"#;
        web.0.insert(LATEST_HTML.into(), page.into());
        assert_eq!(check_latest(&web)?, release("v4.3.2")?);
        for (config, key) in [
            ("", "F7"),
            ("open_key = 119 ; F8", "F8"),
            ("open_key=F4", "F4"),
        ] {
            assert_eq!(open_key(config), key);
        }
        Ok(())
    }
}
