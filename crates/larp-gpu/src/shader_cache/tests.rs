use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::*;

#[path = "../../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

static CACHED_COUNTS_LOCK: Mutex<()> = Mutex::new(());

fn lock_cached() -> MutexGuard<'static, ()> {
    CACHED_COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

struct TempCacheDir(PathBuf);

impl TempCacheDir {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "larp-shader-cache-test-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp shader cache dir");
        Self(path)
    }
}

impl Drop for TempCacheDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

static EMPTY_SWITCHES: BTreeMap<&str, Vec<u8>> = BTreeMap::new();

fn base_settings() -> SettingsKeyInputs<'static> {
    SettingsKeyInputs {
        loop_limit: larp_shader::emit::DEFAULT_LOOP_LIMIT,
        view_heap_limit: 1_000_000,
        view_title_limit: 524_288,
        host_uses_wave32: true,
        host_nvidia: false,
        host_float_bits: 0,
        shader_opt: 0x7f,
        loop_report: false,
        mesh_edge_flags: false,
        single_return: false,
        extra_switches: &EMPTY_SWITCHES,
    }
}

fn base_inputs() -> BuildKeyInputs<'static> {
    BuildKeyInputs {
        sources_digest: [0x42; 32],
        settings: base_settings(),
    }
}

fn sample_shader(seed: u8) -> HostShader {
    let s = u32::from(seed);
    HostShader {
        stage: HwStage::Cs,
        dxil: vec![0x44, 0x58, 0x42, 0x43, seed, seed.wrapping_add(1)],
        user_data: vec![UserData {
            index: s,
            slot: seed,
            root: RootType::Table,
            dword: s + 3,
        }],
        samplers: vec![[1 + s, 2 + s, 3 + s, 4 + s]],
        static_samplers: vec![StaticSampler {
            filter: 0x55,
            address: [1, 2, 3],
            mip_lod_bias: -0.5 + f32::from(seed) * 0.25,
            max_anisotropy: 16,
            comparison: 4,
            border: 1,
            min_lod: 0.25,
            max_lod: 12.75,
        }],
        root_cbvs: vec![seed],
        root_srvs: vec![seed.wrapping_add(2)],
        root_uavs: vec![seed.wrapping_add(4)],
        root_indexed_views: vec![RootIndexedView {
            table_slot: seed,
            constant_slot: seed.wrapping_add(1),
            constant_dword: s + 1,
            byte_offset: 32,
            shift: 2,
        }],
        half_views: vec![(seed, 4)],
        half_accesses: 2,
        lds_meetings: [1, 2],
        constant_reads: vec![(seed, 8, 12, 0)],
        slot_views: vec![(seed, 12)],
        packed_shifts: seed & 1 != 0,
    }
}

#[test]
fn host_nvidia_changes_settings_and_build_digests() {
    let non_nv = base_inputs();
    let nv = BuildKeyInputs {
        settings: SettingsKeyInputs {
            host_nvidia: true,
            ..non_nv.settings
        },
        ..non_nv
    };
    assert_ne!(
        settings_digest_from(&non_nv.settings),
        settings_digest_from(&nv.settings),
        "NVIDIA host_nvidia() flag must isolate cached shader translations"
    );
    assert_ne!(build_digest(&non_nv), build_digest(&nv));
}

#[test]
fn build_digest_excludes_pkg_version_and_distinguishes_every_setting() {
    let base = base_inputs();
    let baseline = build_digest(&base);
    assert_eq!(baseline, build_digest(&base_inputs()));
    assert_ne!(
        build_digest(&BuildKeyInputs {
            sources_digest: [0x99; 32],
            ..base
        }),
        baseline
    );
    assert_ne!(
        build_digest(&BuildKeyInputs {
            settings: SettingsKeyInputs {
                host_uses_wave32: false,
                ..base.settings
            },
            ..base
        }),
        baseline
    );
    assert_ne!(
        build_digest(&BuildKeyInputs {
            settings: SettingsKeyInputs {
                loop_report: true,
                ..base.settings
            },
            ..base
        }),
        baseline
    );
    assert_ne!(
        build_digest(&BuildKeyInputs {
            settings: SettingsKeyInputs {
                mesh_edge_flags: true,
                ..base.settings
            },
            ..base
        }),
        baseline
    );
    assert_ne!(
        build_digest(&BuildKeyInputs {
            settings: SettingsKeyInputs {
                single_return: true,
                ..base.settings
            },
            ..base
        }),
        baseline
    );
    let mut extra = BTreeMap::new();
    extra.insert("LARP_EXTRA_TEST", b"1".to_vec());
    assert_ne!(
        build_digest(&BuildKeyInputs {
            settings: SettingsKeyInputs {
                extra_switches: &extra,
                ..base.settings
            },
            ..base
        }),
        baseline
    );
}

#[test]
fn collect_extra_switches_skips_typed_switches_and_unset_entries() {
    let all_set = collect_extra_switches(larp_shader::SWITCHES, |_| Some(OsString::from("1")));
    for sw in [
        "LARP_HOST_FLOAT",
        "LARP_SHADER_LOOP_LIMIT",
        "LARP_SHADER_OPT",
        "LARP_LOOP_REPORT",
        "LARP_MESH_EDGE_FLAGS",
    ] {
        assert!(!all_set.contains_key(sw), "{sw} should be typed, not extra");
    }
    let none_set = collect_extra_switches(larp_shader::SWITCHES, |_| None);
    assert!(none_set.is_empty());
}

#[test]
fn per_hash_rule_change_invalidates_only_affected_container() {
    let _guard = lock_cached();
    let dir = TempCacheDir::new();
    let cache = Cache::open(&dir.0).expect("open cache");
    let build_key = [0x33; 32];
    let container_a = b"console-dxbc-container-A";
    let container_b = b"console-dxbc-container-B";
    let rules_a = [0xA0; 32];
    let rules_b_v1 = [0xB1; 32];
    let rules_b_v2 = [0xB2; 32];
    let shader_a = sample_shader(1);
    let shader_b_v1 = sample_shader(2);
    let shader_b_v2 = sample_shader(3);
    let calls_a = AtomicUsize::new(0);
    let calls_b = AtomicUsize::new(0);

    let got_a = cached(&cache, "shader.dxil", &build_key, true, false, &rules_a, container_a, |_| {
        calls_a.fetch_add(1, Ordering::Relaxed);
        Ok(shader_a.clone())
    })
    .unwrap();
    assert_eq!(got_a, shader_a);
    let got_b1 = cached(&cache, "shader.dxil", &build_key, true, false, &rules_b_v1, container_b, |_| {
        calls_b.fetch_add(1, Ordering::Relaxed);
        Ok(shader_b_v1.clone())
    })
    .unwrap();
    assert_eq!(got_b1, shader_b_v1);

    let reopened = Cache::open(&dir.0).expect("reopen cache");
    calls_a.store(0, Ordering::Relaxed);
    calls_b.store(0, Ordering::Relaxed);
    let warm_a = cached(&reopened, "shader.dxil", &build_key, true, false, &rules_a, container_a, |_| {
        panic!("container A must hit disk when only B's rules changed");
    })
    .unwrap();
    assert_eq!(warm_a, shader_a);
    let updated_b = cached(&reopened, "shader.dxil", &build_key, true, false, &rules_b_v2, container_b, |_| {
        calls_b.fetch_add(1, Ordering::Relaxed);
        Ok(shader_b_v2.clone())
    })
    .unwrap();
    assert_eq!(updated_b, shader_b_v2);
    assert_eq!(calls_b.load(Ordering::Relaxed), 1);
}

#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let dir = TempCacheDir::new();
    let cache = Cache::open(&dir.0).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir.0).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
}
