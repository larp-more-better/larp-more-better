//! Wave 10 Mega Pack translator toggle switches (S0 shared stubs).

use super::{parse_opt_active_flag, read_opt_override, with_opt_override};

thread_local! {
    static W10_PR3260_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W10_PR3854_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W10_MESH_DYN_COUNTS_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W10_PR3908_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W10_PR3510_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W10_PR3883_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static W10_PR3887_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn parse_opt_active_default_on(spec: &str, flag_name: &str) -> bool {
    for raw in spec.split(',') {
        let tok = raw.trim();
        if let Some((k, v)) = tok.split_once('=') {
            if k.trim().eq_ignore_ascii_case(flag_name) {
                let v = v.trim();
                return !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"));
            }
        }
    }
    true
}

/// Whether W10-PR3260 (mirror makeup CB_SHADER_MASK compact export) is enabled (default ON; Bank 1 can flip OFF).
pub fn w10_pr3260_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_PR3260_OVERRIDE.with(|o| {
        o.get().unwrap_or_else(|| {
            *ENV_ENABLED.get_or_init(|| {
                parse_opt_active_default_on(
                    &std::env::var("LARP_OPT_ACTIVE").unwrap_or_default(),
                    "W10-PR3260",
                )
            })
        })
    })
}

pub fn with_w10_pr3260<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_PR3260_OVERRIDE, on, f)
}

/// Whether W10-PR3854-LINEAR-ATLAS (rebased on #3096 input) is enabled (default OFF; Bank 1 second-bank PSO).
pub fn w10_pr3854_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_PR3854_OVERRIDE.with(|o| read_opt_override(o, &ENV_ENABLED, "W10-PR3854-LINEAR-ATLAS"))
}

pub fn with_w10_pr3854<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_PR3854_OVERRIDE, on, f)
}

/// Whether W10-MESH-DYN-COUNTS (Bad3r feab22d6d4 dynamic mesh counts) is enabled (default OFF; Bank 1 second-bank PSO).
pub fn w10_mesh_dyn_counts_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_MESH_DYN_COUNTS_OVERRIDE.with(|o| read_opt_override(o, &ENV_ENABLED, "W10-MESH-DYN-COUNTS"))
}

pub fn with_w10_mesh_dyn_counts<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_MESH_DYN_COUNTS_OVERRIDE, on, f)
}

/// Whether W10-PR3908 (Lower::wave_base single-writer LDS zero + 1 atomic/wave) is enabled (default OFF).
pub fn w10_pr3908_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_PR3908_OVERRIDE.with(|o| read_opt_override(o, &ENV_ENABLED, "W10-PR3908"))
}

pub fn with_w10_pr3908<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_PR3908_OVERRIDE, on, f)
}

/// Whether W10-PR3510 (reciprocal/vector-load pairs) is enabled (default OFF).
pub fn w10_pr3510_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_PR3510_OVERRIDE.with(|o| read_opt_override(o, &ENV_ENABLED, "W10-PR3510"))
}

pub fn with_w10_pr3510<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_PR3510_OVERRIDE, on, f)
}

/// Whether W10-PR3883 (float-phi retyping) is enabled (default OFF).
pub fn w10_pr3883_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_PR3883_OVERRIDE.with(|o| read_opt_override(o, &ENV_ENABLED, "W10-PR3883"))
}

pub fn with_w10_pr3883<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_PR3883_OVERRIDE, on, f)
}

/// Whether W10-PR3887 (guarded branch facts) is enabled (default OFF).
pub fn w10_pr3887_enabled() -> bool {
    static ENV_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    W10_PR3887_OVERRIDE.with(|o| read_opt_override(o, &ENV_ENABLED, "W10-PR3887"))
}

pub fn with_w10_pr3887<R>(on: bool, f: impl FnOnce() -> R) -> R {
    with_opt_override(&W10_PR3887_OVERRIDE, on, f)
}

#[allow(dead_code)]
fn _keep_parse_used(s: &str, f: &str) -> bool {
    parse_opt_active_flag(s, f)
}
