use super::*;
use larp_settings_core::{
    pipeline::{FeatureStatus, FgBackend},
    registry::{self, RAW_BLOCK_REGISTRY, REGISTRY, SettingId},
    toml::LmbValue,
};

fn installation(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("bin"))?;
    fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;
    fs::write(root.join("bin/larp.exe"), b"non-executable fixture")?;
    fs::write(root.join("title.exe"), [])?;
    for name in discover::GAME_FILES {
        fs::write(root.join(name), [])?;
    }
    Ok(())
}

fn open(root: &Path) -> Result<AppState> {
    let app = AppState::open(root, root.join("art"), true)?;
    ensure!(app.writable(), "{:?}", app.banner);
    Ok(app)
}

#[test]
fn fluxer_quoted_paths_and_semicolon_comments_in_env_and_lmb_toml() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    installation(root)?;
    fs::write(
        root.join("env.ini"),
        r#"LARP_CACHE_DIR = "E:\My Cache" ; user comment"#,
    )?;
    let a = open(root)?;
    let migrated = saved(&a)?;
    assert_eq!(migrated.meta.cache_dir, r"E:\My Cache");
    assert!(!migrated.overrides.contains_key("LARP_CACHE_DIR"));
    fs::write(
        root.join("lmb.toml"),
        "[meta]\ncache_dir = \"E:\\My Cache\" ; comment\n",
    )?;
    assert_eq!(open(root)?.cfg.meta.cache_dir, r"E:\My Cache");
    Ok(())
}

#[test]
fn fluxer_dirty_v053_v060_folder_migration_preserves_saves_and_quarantines_shaders() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    installation(root)?;
    let stale_options = [
        ("_console", "x"),
        ("launcher_pacing", "manual"),
        ("dynamic_depth_bias", "on"),
        ("dlc_ultimate_edition", "on"),
        ("launcher_language", "en"),
        ("nv_vsync", "1"),
        ("vibrance", "0.5"),
        ("dark_edges", "off"),
        ("lumasharpen", "on"),
    ];
    let mut options = String::from("[launcher]\nlauncher_setup = 1\n");
    for (key, value) in stale_options {
        options.push_str(&format!("{key} = {value}\n"));
    }
    fs::write(root.join("options.ini"), &options)?;
    let data = root.join("data/7952987A");
    let saves = data.join("saves");
    fs::create_dir_all(&saves)?;
    let save_files: [(&str, &[u8]); 2] = [
        ("slot0.sav", b"\x00\xffslot0\r\n"),
        ("slot1.sav", b"\x01slot1\x00"),
    ];
    for (file, bytes) in save_files {
        fs::write(saves.join(file), bytes)?;
    }
    fs::write(
        data.join("settings.ini"),
        "[picture]\ntree_tessellation_enabled = on\n",
    )?;
    let shaders = root.join("bin/shader-replace");
    fs::create_dir(&shaders)?;
    fs::write(shaders.join("old.dxil"), b"stale shader override")?;

    let mut a = open(root)?;
    let report = a.migration.as_ref().context("migration notice")?;
    assert!(report.migrated && report.tree_tess_carryover);
    assert_eq!(report.dropped_dead_keys, 7); // Launcher pacing -> display.frame_pacing; dark_edges -> graphics.vignette.
    let archive = report.archived_dir.as_ref().context("legacy archive")?;
    assert_eq!(fs::read_to_string(archive.join("options.ini"))?, options);
    assert!(!root.join("options.ini").exists());
    let text = fs::read_to_string(root.join("lmb.toml"))?;
    for (key, _) in stale_options {
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with(&format!("{key} ="))),
            "{key} carried over"
        );
    }
    assert_eq!(a.cfg.display.frame_pacing, "manual");
    assert!(!a.cfg.graphics.vignette);
    assert!(a.cfg.graphics.tree_tessellation_enabled);

    let quarantine = a
        .quarantine
        .as_ref()
        .context("shader quarantine notice")?
        .quarantined_to
        .clone();
    assert!(!shaders.exists());
    assert_eq!(
        fs::read(quarantine.join("old.dxil"))?,
        b"stale shader override"
    );
    assert_eq!(a.page, Page::Home);
    frame(&mut a)?;
    click(&mut a, TREE_FIX)?;
    assert!(!saved(&a)?.graphics.tree_tessellation_enabled);
    assert!(
        !a.banners()
            .iter()
            .any(|b| b.buttons.iter().any(|&(id, _)| id == TREE_FIX))
    );
    frame(&mut a)?;
    click(&mut a, QUAR_RESTORE)?;
    assert!(!quarantine.exists() && a.quarantine.is_none());
    assert_eq!(
        fs::read(shaders.join("old.dxil"))?,
        b"stale shader override"
    );
    for (file, bytes) in save_files {
        assert_eq!(fs::read(saves.join(file))?, bytes);
    }
    Ok(())
}

#[test]
fn all_registry_rows_keep_their_canonical_locations_defaults_and_domains() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = app(dir.path())?;
    let default = LmbDoc::new();
    assert!(ROW + ROWS.len() as u32 <= TITLE);
    assert_eq!(ROWS.len(), REGISTRY.len() + RAW_BLOCK_REGISTRY.len());
    a.set_row(key("gyro_mode"), "always")?;
    for def in REGISTRY {
        let row = ROWS.iter().enumerate().find(|(_, row)| {
            matches!(row.source, SearchHit::Setting(candidate) if candidate.id == def.id)
        });
        let (i, row) = row.with_context(|| format!("{} missing", def.key))?;
        assert_eq!(row.location(), (def.section, def.key));
        assert_eq!(row.value(&default), def.default);
        assert_eq!(row.title, def.label);
        let help = match def.when {
            registry::When::Live => "Can be changed in F10 during play.",
            registry::When::FrameReset => "Takes effect when the game resets the renderer.",
            registry::When::Restart => "Takes effect on game restart.",
        };
        assert_eq!(row.help, help, "{}", def.key);
        let page = PAGES
            .into_iter()
            .find(|p| p.section() == Some(row.section))
            .unwrap();
        a.goto(page);
        assert!(
            a.items().contains(&Item::Row(i)),
            "{} missing from {page:?}",
            def.key
        );
        let values = match def.kind {
            registry::Kind::Enum(choices) => {
                assert_eq!(
                    row.choices()
                        .iter()
                        .map(|(v, _)| v.as_str())
                        .collect::<Vec<_>>(),
                    choices.iter().map(|choice| choice.text).collect::<Vec<_>>()
                );
                choices
                    .iter()
                    .map(|choice| choice.text.to_owned())
                    .collect::<Vec<_>>()
            }
            registry::Kind::FloatStep { values } => values.iter().map(f64::to_string).collect(),
            registry::Kind::Bool => vec!["on".into(), "off".into()],
            registry::Kind::IntRange { min, max, .. } => vec![min.to_string(), max.to_string()],
            registry::Kind::Text if def.id == SettingId::ExtraIds => {
                vec!["ABCD1234, WXYZ9876".into()]
            }
            registry::Kind::Text => vec!["2".into()],
        };
        for value in values {
            let mut cfg = LmbConfig::default();
            assert!(row.accepts(&value), "{} rejected {value}", def.key);
            row.set(&mut cfg, &value);
            let doc = LmbDoc::parse(&cfg.document().to_toml());
            let follows_vsync = def.id == SettingId::SyncInterval && value == "0";
            assert_eq!(
                doc.get(def.section, def.key).is_some(),
                !follows_vsync,
                "{} stored {value}",
                def.key
            );
            assert_eq!(row.value(&doc), value, "{}", def.key);
        }
    }
    a.goto(Page::Experimental);
    assert!(
        !a.items()
            .iter()
            .any(|item| matches!(item, Item::Row(i) if ROWS[*i].section == Section::Raw))
    );
    a.activate(RAW_TOGGLE, 1, None)?;
    for raw in RAW_BLOCK_REGISTRY {
        let i = key(raw.key);
        assert!(a.items().contains(&Item::Row(i)), "{}", raw.key);
        assert_eq!(ROWS[i].help, "Takes effect on game restart.", "{}", raw.key);
        a.set_row(i, raw.choices[0].text)?;
        assert!(a.settings.get("raw_block", raw.key).is_some());
    }
    a.flush()?;
    let doc = store::load_lmb(dir.path())?.document();
    for raw in RAW_BLOCK_REGISTRY {
        assert!(doc.get("raw_block", raw.key).is_some(), "{}", raw.key);
    }
    Ok(())
}

#[test]
fn controls_follow_shared_search_and_unified_dropdowns() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = app(dir.path())?;
    a.goto(Page::Home);
    a.input(Input::Char('/'))?;
    assert_eq!(a.page, Page::Graphics);
    assert!(a.search_focused);
    for c in "aim vignette".chars() {
        a.input(Input::Char(c))?;
    }
    assert!(a.items().contains(&Item::Row(key("aim_vignette"))));
    for legacy in [
        "frame_generator",
        "streamline",
        "xess_fg",
        "reflex",
        "frame_warp",
    ] {
        assert!(!ROWS.iter().any(|row| row.key == legacy));
    }
    for (name, value) in [
        ("fg_backend", "dlss_streamline"),
        ("fg_multiplier", "3x"),
        ("latency_mode", "frame_warp"),
    ] {
        a.settings_search = name.into();
        let i = key(name);
        a.row_activate(i, 1, None)?;
        let j = a
            .choices(i)
            .iter()
            .position(|(token, _)| token == value)
            .unwrap();
        assert!(a.items().contains(&Item::Choice(i, j)));
        a.activate(CHOICE + j as u32, 1, None)?;
        assert_eq!(ROWS[i].value(&a.settings), value);
    }
    a.flush()?;
    Ok(())
}

#[test]
fn templates_apply_detect_custom_and_round_trip_portably() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = app(dir.path())?;
    let default_export = dir.path().join("defaults.toml");
    a.export_preset_file(default_export.clone())?;
    assert!(
        presets::import_preset(&fs::read_to_string(default_export)?)?
            .stripped_keys
            .is_empty()
    );

    for (i, template) in BUILTIN_PRESETS.iter().enumerate() {
        a.preset(i)?;
        assert_eq!(a.active_preset(), template.name);
        assert_eq!(
            presets::detect_active_preset(&a.settings, &BUILTIN_PRESETS[..]),
            template.name
        );
        a.set_row(key("upscaler_mode"), "native")?;
        assert_eq!(a.active_preset(), "Custom");
        assert_eq!(
            presets::detect_active_preset(&a.settings, &BUILTIN_PRESETS[..]),
            "Custom"
        );
        a.flush()?;
    }
    a.preset(0)?;
    // Non-template-owned edits also update the label.
    a.set_row(key("boot_hint"), "off")?;
    assert_eq!(a.subtitle(), "Custom");
    a.flush()?;
    a.reload_cfg();
    assert_eq!(a.subtitle(), "Custom");

    a.save_now("Machine settings", |cfg| {
        cfg.meta.cache_dir = dir.path().join("my-cache").to_string_lossy().into_owned();
        cfg.display.monitor = "2".into();
        cfg.addons.extra_ids = vec!["PRIVATEID".into()];
        cfg.updates.channel = "experimental".into();
        cfg.overrides.insert("LARP_FG_BACKEND".into(), "off".into());
        Ok(())
    })?;
    let exported = dir.path().join("portable.toml");
    a.export_preset_file(exported.clone())?;
    let export = fs::read_to_string(&exported)?;
    for token in [
        "my-cache",
        "monitor =",
        "PRIVATEID",
        "[addons]",
        "[updates]",
        "[overrides]",
    ] {
        assert!(!export.contains(token), "{token}");
    }
    assert!(presets::import_preset(&export)?.stripped_keys.is_empty());
    let incoming = dir.path().join("incoming.toml");
    fs::write(
        &incoming,
        "[meta]\nname='Test preset'\ncache_dir='D:/private'\n[graphics]\ntexture_detail='2 levels down'\n[display]\nmonitor='3'\n[addons]\nextra_ids=['OTHERID']\n[updates]\nchannel='stable'\n[overrides]\nLARP_FG_BACKEND='fsr'\n",
    )?;
    a.input(Input::DropFiles(vec![incoming]))?;
    assert_eq!(a.active_preset(), "Test preset");
    assert_eq!(
        ROWS[key("texture_detail")].value(&a.settings),
        "2 levels down"
    );
    assert_eq!(a.cfg.display.monitor, "2");
    assert_eq!(a.cfg.addons.extra_ids, ["PRIVATEID"]);
    assert_eq!(a.cfg.updates.channel, "experimental");
    assert_eq!(a.cfg.overrides["LARP_FG_BACKEND"], "off");
    assert!(
        a.preset_notice
            .as_deref()
            .unwrap()
            .contains("overrides.LARP_FG_BACKEND")
    );
    let reopened = AppState::open(dir.path(), dir.path().join("art"), true)?;
    assert_eq!(reopened.active_preset(), "Test preset");
    assert!(
        preset_library::discover(dir.path())
            .iter()
            .any(|p| p.name == "Test preset")
    );
    Ok(())
}

fn ada() -> discover::Hardware {
    discover::Hardware {
        vendor: Some(0x10de),
        gpu: Some("GeForce RTX 4090".into()),
        gpu_arch: Some("ada".into()),
        hags_enabled: Some(true),
        dedicated_mib: Some(24 * 1024),
        ..Default::default()
    }
}

#[test]
fn shared_pipeline_blocks_requested_features_and_launcher_fixes_converge() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = app(dir.path())?;
    a.hw = ada();
    for (file, bytes) in [
        ("bin/dlssnr/fp8/nvngx_dlssnr.dll", b"fp8".as_slice()),
        ("bin/dlss/nvngx_dlssg.dll", b"fg"),
        ("bin/mfg/MFGUnlocker.dll", b"mfg"),
    ] {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, bytes)?;
    }
    a.save_now("Requested pipeline", |cfg| {
        cfg.edit_document(|doc| {
            doc.set("graphics", "dlss_nr", LmbValue::Bool(true));
            doc.set("graphics", "fg_backend", "dlss_streamline");
            doc.set("graphics", "fg_multiplier", "3x");
        });
        Ok(())
    })?;
    assert!(
        matches!(&a.pipeline.dlss5_nr.status, FeatureStatus::Blocked { reason, .. } if reason.contains("FP16"))
    );
    assert!(
        matches!(&a.pipeline.frame_gen.status, FeatureStatus::Blocked { reason, .. } if reason.contains("Streamline"))
    );
    assert_eq!(a.pipeline.fg_backend, FgBackend::Off);
    for id in ["dlss_nr", "fg"] {
        let i = a
            .guardrails
            .iter()
            .position(|guard| guard.id == id)
            .unwrap();
        a.activate(GUARD + i as u32 * 4, 1, None)?;
        assert!(a.guardrails.iter().all(|guard| guard.id != id));
    }
    assert!(!store::load_lmb(dir.path())?.graphics.dlss_nr);

    fs::create_dir_all(dir.path().join("bin/streamline"))?;
    for leaf in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.pcl.dll",
        "sl.reflex.dll",
    ] {
        fs::write(dir.path().join("bin/streamline").join(leaf), b"fixture")?;
    }
    a.hw.monitors.push(discover::MonitorInfo {
        hdr_capable: Some(false),
        ..Default::default()
    });
    a.save_now("Streamline with blocked HDR", |cfg| {
        cfg.edit_document(|doc| {
            doc.set("graphics", "fg_backend", "dlss_streamline");
            doc.set("graphics", "fg_multiplier", "3x");
            doc.set("graphics", "mfg_unlocker", "on");
            doc.set("display", "hdr", LmbValue::Bool(true));
        });
        Ok(())
    })?;
    assert_eq!(a.pipeline.fg_backend, FgBackend::DlssStreamline);
    assert_eq!(a.pipeline.mfg_unlocker.effective, "on");
    assert!(matches!(
        &a.pipeline.hdr.status,
        FeatureStatus::Blocked { .. }
    ));
    let i = a
        .guardrails
        .iter()
        .position(|guard| guard.id == "hdr")
        .unwrap();
    a.activate(GUARD + i as u32 * 4, 1, None)?;
    assert!(matches!(a.pipeline.hdr.status, FeatureStatus::Off));
    assert_eq!(a.pipeline.fg_backend, FgBackend::DlssStreamline);
    Ok(())
}

#[test]
fn overrides_are_resolved_and_the_row_is_read_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = app(dir.path())?;
    a.hw = ada();
    a.save_now("Override", |cfg| {
        cfg.overrides
            .insert("LARP_LATENCY_MODE".into(), "ignored".into());
        cfg.overrides.insert("LARP_REFLEX".into(), "2".into());
        Ok(())
    })?;
    assert_eq!(a.pipeline.latency.effective, "reflex_boost");
    assert!(matches!(
        a.pipeline.latency.status,
        FeatureStatus::OverriddenByEnv { .. }
    ));
    assert!(a.overridden(key("latency_mode")));
    assert!(a.set_row(key("latency_mode"), "off").is_err());
    Ok(())
}

#[test]
fn game_owner_locks_all_saves_and_exit_reloads_f10_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut a = app(root)?;
    a.goto(Page::Graphics);
    let path = root.join("lmb.toml");
    let marker = larp_settings_core::lock::lock_path(&path);
    let previous = fs::read(&path)?;
    // Use an executable outside the installation so only the marker can lock it.
    let engine = tempfile::tempdir()?;
    let exe = engine.path().join("larp.exe");
    let keep_alive = engine.path().join("keep-alive");
    fs::copy(std::env::current_exe()?, &exe)?;
    fs::write(&keep_alive, [])?;
    let (_, module) = module_path!()
        .split_once("::")
        .context("fixture module name")?;
    let mut child = std::process::Command::new(&exe)
        .arg("--exact")
        .arg(format!("{module}::settings_owner_fixture"))
        .env("LARP_TEST_SETTINGS_OWNER", engine.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let ready = engine.path().join("ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.try_exists()? {
        ensure!(
            child.try_wait()?.is_none(),
            "settings owner fixture exited during startup"
        );
        ensure!(
            Instant::now() < deadline,
            "settings owner fixture did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = child.id();
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    fs::write(&marker, format!("pid = {pid}\nstarted_unix = 1\n"))?;
    launch::ensure_idle(root)?;
    assert!(!marker.exists());

    fs::write(&marker, format!("pid = {pid}\nstarted_unix = {started}\n"))?;
    assert!(launch::ensure_idle(root).is_err());
    assert!(marker.is_file());
    let i = key("texture_detail");
    assert!(a.set_row(i, "1 level down").is_err());
    a.next_game_probe = Instant::now();
    a.poll()?;
    assert!(!a.enabled(i));
    assert!(a.banners()[0].text.contains("edit settings in F10"));
    assert!(store::save_lmb(root, &a.cfg, "concurrent").is_err());
    assert_eq!(fs::read(&path)?, previous);
    let mut game_doc = LmbDoc::parse(std::str::from_utf8(&previous)?);
    game_doc.set("graphics", "texture_detail", "2 levels down");
    fs::write(&path, game_doc.to_toml())?;
    a.next_game_probe = Instant::now();
    a.poll()?;
    assert_eq!(a.value_label(i), "Full");
    fs::remove_file(keep_alive)?;
    assert!(child.wait()?.success());
    a.next_game_probe = Instant::now();
    a.poll()?;
    assert!(!marker.exists());
    assert_eq!(ROWS[i].value(&a.settings), "2 levels down");
    assert!(a.enabled(i));

    let (status, _) = launch(&mut a);
    assert!(!a.enabled(i));
    assert!(a.set_row(i, "1 level down").is_err());
    game_doc.set("graphics", "texture_detail", "1 level down");
    fs::write(path, game_doc.to_toml())?;
    *status.lock().unwrap() = Some(0);
    assert_eq!(a.poll()?, Action::Restore);
    assert_eq!(ROWS[i].value(&a.settings), "1 level down");
    Ok(())
}

#[test]
fn settings_owner_fixture() -> Result<()> {
    let Some(dir) = std::env::var_os("LARP_TEST_SETTINGS_OWNER") else {
        return Ok(());
    };
    let dir = Path::new(&dir);
    fs::write(dir.join("ready"), [])?;
    let keep_alive = dir.join("keep-alive");
    let deadline = Instant::now() + Duration::from_secs(30);
    while keep_alive.try_exists()? {
        ensure!(
            Instant::now() < deadline,
            "settings owner fixture timed out"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn canonical_migration_backs_up_the_original_exactly_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    installation(root)?;
    let before = b"[display]\nsync_interval=2\n[graphics]\nframe_generator='dlss'\nframe_generation='2x'\nstreamline='on'\n[graphics.game]\nsync_interval=4\naim_vignette=false\n[future.nested]\nfoo={ value=42 }\n";
    let path = root.join("lmb.toml");
    let bak = root.join("lmb.toml.bak");
    fs::write(&path, before)?;
    let mut a = open(root)?;
    assert_eq!(fs::read(&bak)?, before);
    assert_eq!(
        a.settings.get("display", "sync_interval"),
        Some(&LmbValue::Int(2))
    );
    assert_eq!(
        a.settings
            .get("graphics", "fg_backend")
            .and_then(LmbValue::as_str),
        Some("dlss_streamline")
    );
    assert_eq!(
        a.settings.get("graphics", "aim_vignette"),
        Some(&LmbValue::Bool(false))
    );
    assert_eq!(a.settings.section("graphics.game").count(), 0);
    a.set_row(key("boot_hint"), "off")?;
    a.flush()?;
    let current = fs::read_to_string(path)?;
    assert!(
        LmbDoc::parse(&current)
            .get("future.nested", "foo")
            .is_some()
    );
    assert_eq!(fs::read(bak)?, before);
    Ok(())
}

#[test]
fn legacy_skodar_fg_backend_silently_migrates_to_dlss_streamline_and_is_not_in_dropdown()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    installation(root)?;
    fs::write(
        root.join("lmb.toml"),
        "[graphics]\nfg_backend = \"skodar\"\nfg_multiplier = \"2x\"\n",
    )?;
    let mut a = open(root)?;
    let fg_row = key("fg_backend");
    let choices = a.choices(fg_row);
    assert!(
        choices
            .iter()
            .all(|(token, label)| token != "skodar"
                && !label.to_ascii_lowercase().contains("skodar")),
        "retired skodar must not appear in fg_backend dropdown: {choices:?}"
    );
    assert_eq!(
        choices
            .iter()
            .filter(|(token, _)| token == "dlss_streamline")
            .count(),
        1
    );
    assert_eq!(ROWS[fg_row].value(&a.settings), "dlss_streamline");
    assert_eq!(
        store::load_lmb(root)?
            .document()
            .get("graphics", "fg_backend"),
        Some(&LmbValue::from("dlss_streamline"))
    );
    a.save_now("Confirm migrated fg_backend", |_| Ok(()))?;
    let on_disk = fs::read_to_string(root.join("lmb.toml"))?;
    assert!(
        on_disk.contains("fg_backend = \"dlss_streamline\""),
        "{on_disk}"
    );
    assert!(!on_disk.contains("skodar"), "{on_disk}");
    Ok(())
}

#[test]
fn dirty_config_preset_switch_wipes_quality_and_raw_keys_and_preserves_personal_keys() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut a = app(root)?;
    a.save_now("Seed dirty quality & personal settings", |cfg| {
        cfg.edit_document(|doc| {
            doc.set("graphics", "lod_scale", "4");
            doc.set("graphics", "view_distance", "1.5");
            doc.set("graphics", "rt_ultra", "max");
            doc.set("raw_block", "grass_lod", "ultra");
            doc.set("display", "frame_rate", LmbValue::Int(120));
            doc.set("display", "hdr_paper_white", LmbValue::Int(250));
        });
        Ok(())
    })?;

    // Apply PS5 Pro preset (index 0) and verify save + reload cleanliness.
    a.preset(0)?;
    assert_eq!(a.active_preset(), "ps5_pro");
    let reloaded = store::load_lmb(root)?;
    let doc = reloaded.document();
    assert_eq!(doc.get("meta", "profile"), Some(&LmbValue::from("ps5_pro")));
    assert_eq!(
        presets::detect_active_preset(&doc, &BUILTIN_PRESETS[..]),
        "ps5_pro"
    );
    assert!(doc.get("graphics", "lod_scale").is_none());
    assert!(doc.get("graphics", "view_distance").is_none());
    assert_eq!(
        doc.get("graphics", "rt_ultra"),
        Some(&LmbValue::from("off"))
    );
    assert!(doc.get("raw_block", "grass_lod").is_none());
    assert_eq!(reloaded.display.frame_rate, 120);
    assert_eq!(reloaded.display.hdr_paper_white, 250);

    // PS5 Pro -> High End PC parity: all 11 RT/lighting keys remain at >= PS5 Pro quality.
    a.preset(4)?;
    assert_eq!(a.active_preset(), "high_end_pc");
    let reloaded = store::load_lmb(root)?;
    let doc = reloaded.document();
    assert_eq!(
        doc.get("meta", "profile"),
        Some(&LmbValue::from("high_end_pc"))
    );
    assert_eq!(reloaded.display.frame_rate, 120);
    assert_eq!(reloaded.display.hdr_paper_white, 250);
    for (section, key, expected) in [
        ("raw_block", "lighting_quality", "ultra"),
        ("raw_block", "rt_directional_shadows", "low"),
        ("raw_block", "rt_lod_light_shadows", "true"),
        ("raw_block", "rt_dynamic_shadows", "true"),
        ("raw_block", "global_illumination_quality", "high"),
        ("graphics", "reflection_quality", "ultra"),
        ("raw_block", "mirror_quality", "ultra"),
        ("raw_block", "shadow_alpha_tinted_shadows", "true"),
        ("raw_block", "map_msaa", "true"),
        ("raw_block", "directional_screen_space_shadow_quality", "3"),
        ("raw_block", "decoration_resolution_shift", "0"),
    ] {
        assert_eq!(
            doc.get(section, key)
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some(expected),
            "High-End PC parity mismatch on [{section}] {key}"
        );
    }
    Ok(())
}

#[test]
fn rr_raw_gui_row_roundtrips_through_save_lmb_checked_and_keeps_v07_env_minimal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut a = app(root)?;
    let idx = key("rr_raw");
    let row = ROWS[idx];
    assert_eq!(row.title, "Raw reflections");
    assert_eq!(row.section, rows::Section::Advanced);
    assert!(matches!(row.kind, rows::Kind::Toggle));
    assert_eq!(row.default(), "off");
    assert_eq!(row.help, "Takes effect on game restart.");
    assert_eq!(row.value(&a.settings), "off");

    a.goto(Page::Experimental);
    assert!(a.items().contains(&Item::Row(idx)));
    a.set_row(idx, "on")?;
    a.flush()?;

    let reloaded = store::load_lmb(root)?;
    assert_eq!(
        reloaded.document().get("graphics", "rr_raw"),
        Some(&LmbValue::Bool(true))
    );
    assert_eq!(row.value(&reloaded.document()), "on");

    // v07_env stays minimal: rr_raw travels via lmb.toml, not LARP_RR_RAW env var.
    let (env, _) = frontier::v07_env(root, &reloaded, &frontier::Host::default())?;
    assert!(
        !env.contains_key("LARP_RR_RAW"),
        "v07_env must not leak LARP_RR_RAW: {env:?}"
    );
    Ok(())
}

#[test]
fn check_game_owner_surfaces_warning_when_game_lock_blocks_unsaved_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut a = app(root)?;
    let path = root.join("lmb.toml");
    let marker = larp_settings_core::lock::lock_path(&path);

    // Queue an unsaved edit before an external game process takes ownership of lmb.toml.
    a.edit("Frame rate", |c| c.display.frame_rate = 144)?;
    assert!(a.pending.is_some());

    let engine = tempfile::tempdir()?;
    let exe = engine.path().join("larp.exe");
    let keep_alive = engine.path().join("keep-alive");
    fs::copy(std::env::current_exe()?, &exe)?;
    fs::write(&keep_alive, [])?;
    let (_, module) = module_path!()
        .split_once("::")
        .context("fixture module name")?;
    let mut child = std::process::Command::new(&exe)
        .arg("--exact")
        .arg(format!("{module}::settings_owner_fixture"))
        .env("LARP_TEST_SETTINGS_OWNER", engine.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let ready = engine.path().join("ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.try_exists()? {
        ensure!(
            child.try_wait()?.is_none(),
            "settings owner fixture exited during startup"
        );
        ensure!(
            Instant::now() < deadline,
            "settings owner fixture did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = child.id();
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    fs::write(&marker, format!("pid = {pid}\nstarted_unix = {started}\n"))?;

    a.next_game_probe = Instant::now() - Duration::from_secs(1);
    assert!(a.check_game_owner());
    assert!(a.game_running);
    assert!(a.pending.is_none());
    assert!(
        a.save_error
            .as_deref()
            .is_some_and(|msg| msg.contains("unsaved edits") && msg.contains("F10")),
        "expected clear save_error when game lock blocks flush, got: {:?}",
        a.save_error
    );
    assert!(
        a.message.contains("unsaved launcher edits"),
        "expected toast warning, got: {}",
        a.message
    );

    fs::remove_file(keep_alive)?;
    assert!(child.wait()?.success());
    Ok(())
}
