#![cfg_attr(windows, windows_subsystem = "windows")]
mod gui;
#[cfg(windows)]
mod window;
use anyhow::{Context, Result, bail, ensure};
use larp_launcher::{atomic, clean, discover, launch, nv_heap, report, steam_shortcut, store};
use larp_settings::{Map, conflicts::*, legacy, pacing::*, store::Ini};
use std::{env, fs, path::Path, process::ExitCode};
#[derive(Debug)]
struct GameStart;
impl std::fmt::Display for GameStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(larp_ui::i18n::tr("Failed to launch the game process"))
    }
}
fn self_test() -> Result<()> {
    larp_launcher::frontier::matrix()?;
    let l = legacy::load()?;
    ensure!(
        l.index.files["bin/larp.exe"] == legacy::V06_V3
            && l.index.files["bin/larp-znver5.exe"] == legacy::V06_ZEN
    );
    ensure!(legacy::identify(legacy::V06, "larp.exe", "fork").is_none());
    let mut v = Values::from([
        ("frame_generator".into(), "skodar".into()),
        ("streamline".into(), "on".into()),
    ]);
    let orig = v.clone();
    let p = solve(&l.catalog, &l.rules, &v, &Map::new(), &Default::default())?;
    p.apply(&mut v, false)?;
    ensure!(v["streamline"] == "off");
    p.apply(&mut v, true)?;
    ensure!(v == orig);
    let cap = resolve_cap(
        CapRequest::Auto,
        Some(Display {
            num: 144,
            den: 1,
            vrr_confirmed_or_assumed: true,
        }),
        Some(2),
        Policy::default(),
    )
    .context("cap")?;
    ensure!(cap.interval_us == 14468);
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let path = dir.join("options.ini");
    let raw = b"\xef\xbb\xbf; note\r\nframe_cap=auto\r\nvsync=off\r\n";
    atomic(&path, raw)?;
    let edits = store::archive_legacy(dir)?;
    store::apply(dir, &edits)?;
    ensure!(
        store::archive_legacy(dir)?.is_empty()
            && Ini::decode(&fs::read(&path)?)?.values("").len() == 1
    );
    let open = || nv_heap::Record::observe(dir, "fixture", "0", "larp.exe", Some(1024), Some(512));
    open()?.decline(dir)?;
    for _ in 0..20 {
        ensure!(open()?.state == nv_heap::State::Declined)
    }
    let args = launch::args(&dir.join(&l.plan.title), "series-x", &Map::new())?;
    ensure!(args[0] == "run" && args[2] == "--execute");
    println!(
        "PASS v0.6.0 pins=2 fork=read-only rules={} undo=ok cap144=14468us migration=ok decline=20 matrix=24 spawn=0",
        l.rules.rules.len()
    );
    Ok(())
}
fn report_test(root: &Path) -> Result<()> {
    ensure!(root.file_name().is_some_and(|s| s == "fake-root"));
    let logs = root.join("logs");
    clean(&logs)?;
    fs::create_dir_all(&logs)?;
    let p = logs.join("play.log");
    if !p.try_exists()? {
        atomic(
            &p,
            b"fg_boot base=69 path=C:\\Users\\PRIVACY_CANARY\\Game\nexit 0x887A0006\n",
        )?
    }
    let path = report::build(report::ReportPlan {
        include_save: false,
        version: "",
        root,
        canaries: &["PRIVACY_CANARY"],
    })?;
    let url = report::issue_url("v0.6.0", 0x887a0006)?;
    ensure!(url.len() <= 1800);
    println!(
        "PASS report file={} bytes={} privacy=ok url_bytes={}",
        path.file_name().unwrap().to_string_lossy(),
        path.metadata()?.len(),
        url.len()
    );
    Ok(())
}
fn run() -> Result<()> {
    let exe = env::current_exe()?;
    let root = exe.parent().context("launcher path")?;
    let args: Vec<_> = env::args().skip(1).collect();
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut lang = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--lang" && i + 1 < args.len() {
            lang = Some(args[i + 1].to_string());
            args.drain(i..=i + 1);
        } else if let Some(tag) = args[i].strip_prefix("--lang=") {
            lang = Some(tag.to_string());
            args.drain(i..=i);
        } else {
            i += 1;
        }
    }
    larp_ui::i18n::init(lang.as_deref());
    match args.as_slice() {
        ["--hardware-json"] => {
            println!("{}", serde_json::to_string(&discover::hardware())?);
            Ok(())
        }
        ["--play", "--hardware", facts] => std::process::exit(launch::play(root, Some(facts))?),
        ["--play"] => std::process::exit(launch::play(root, None)?),
        ["--self-test", "--fixture", "v0.6.0", "--no-spawn"] | ["--self-test"] => self_test(),
        ["--steam-test", dir] => {
            let id = steam_shortcut::fixture(&std::path::absolute(dir)?)?;
            println!("PASS steam appid={id} options=--play entries=1 slots=5 idempotent=ok");
            Ok(())
        }
        ["--report-test", dir] => report_test(&std::path::absolute(dir)?),
        ["--report"] => {
            let runtime = report::runtime_canaries(root);
            let p = report::build(report::ReportPlan {
                include_save: false,
                version: "",
                root,
                canaries: &runtime.iter().map(String::as_str).collect::<Vec<_>>(),
            })?;
            println!("{}", p.display());
            Ok(())
        }
        ["--add-steam", steam, account] => {
            let launcher = root.join("larp-launcher.exe");
            ensure!(
                launcher.is_file(),
                "place the Windows launcher beside this tool"
            );
            let mut art = vec![root.join("artwork")];
            if let Some(game) = discover::game(root, &discover::steam_roots()) {
                let dir = game.parent().unwrap();
                art.extend([dir.join("artwork"), dir.join("Artwork")])
            }
            if let Ok(base) = larp_launcher::state_dir() {
                art.push(base.join("art"))
            }
            let steam = std::path::absolute(steam)?;
            let id = steam_shortcut::apply(steam_shortcut::Install {
                steam: &steam,
                account: account.parse()?,
                exe: &launcher,
                art: &art,
                proton: cfg!(target_os = "linux"),
            })?;
            println!("Added {id}");
            Ok(())
        }
        ["--gui-smoke", dir] => gui::smoke::run(root, &std::path::absolute(dir)?),
        #[cfg(windows)]
        [] => window::run(root),
        #[cfg(not(windows))]
        [] => self_test(),
        ["--inventory"] => {
            match discover::discover(root) {
                discover::Inventory::Verified(r) => println!("Verified {}", r.version),
                discover::Inventory::ReadOnly(reason) => println!("Read only: {reason}"),
            };
            println!("{}", serde_json::to_string(&discover::hardware())?);
            Ok(())
        }
        _ => bail!(
            "expected [--lang TAG] --play, --inventory, --report, --add-steam ROOT ACCOUNT, --self-test, --steam-test DIR, --gui-smoke DIR, or --report-test DIR"
        ),
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            if env::args_os().nth(1).is_none_or(|s| s == "--play") {
                let message = if env::args_os().nth(1).is_some() || e.is::<GameStart>() {
                    larp_ui::i18n::tf(
                        "Could not start the game.\n\n{0}\n\nSee logs/play.log.err for details.",
                        &[&format!("{e:#}")],
                    )
                } else {
                    larp_ui::i18n::tf(
                        "Could not open Compatibility Launcher.\n\n{0}",
                        &[&format!("{e:#}")],
                    )
                };
                if let Ok(path) = env::current_exe()
                    && let Some(root) = path.parent()
                {
                    let _ = launch::log_failure(root, &message);
                }
                #[cfg(windows)]
                unsafe {
                    use windows::{
                        Win32::UI::WindowsAndMessaging::*,
                        core::{HSTRING, PCWSTR},
                    };
                    let title = HSTRING::from(larp_ui::i18n::tr("Compatibility Launcher"));
                    let _ = MessageBoxW(
                        None,
                        &HSTRING::from(message),
                        PCWSTR(title.as_ptr()),
                        MB_OK | MB_ICONERROR,
                    );
                }
            }
            ExitCode::FAILURE
        }
    }
}
