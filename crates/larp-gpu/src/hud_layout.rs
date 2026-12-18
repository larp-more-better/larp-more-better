//! Experimental minimap placement and scale, applied before HUD composition.
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

static PLACEMENT: AtomicU8 = AtomicU8::new(0);
static NATIVE_5K: AtomicBool = AtomicBool::new(false);
static SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LIVE: AtomicBool = AtomicBool::new(false);
static ACTIVE_STAGE: AtomicU64 = AtomicU64::new(0);

pub fn enable_live(stage: (u32, u32)) {
    set_active_virtual_size(stage);
    LIVE.store(true, Ordering::Release);
}

pub fn live() -> bool {
    LIVE.load(Ordering::Acquire)
}

pub fn set_active_virtual_size(stage: (u32, u32)) {
    ACTIVE_STAGE.store(u64::from(stage.0) | u64::from(stage.1) << 32, Ordering::Release);
}

pub fn active_virtual_size() -> Option<(u32, u32)> {
    let value = ACTIVE_STAGE.load(Ordering::Acquire);
    (value != 0).then_some((value as u32, (value >> 32) as u32))
}

pub fn ask_placement(value: Option<f64>) {
    let choice = match value {
        None => 0,
        Some(1.0) => 2,
        Some(_) => 1,
    };
    PLACEMENT.store(choice, Ordering::Relaxed);
}

/// Called only for the supported retail Series X 5120x2160 output, before
/// allocating its UI. Other resolutions retain their existing opt-in behavior.
pub fn enable_native_5k_ui() {
    NATIVE_5K.store(true, Ordering::Release);
}

pub fn ask_scale(value: f64) {
    let value = if value.is_finite() { value.clamp(0.5, 1.5) as f32 } else { 1.0 };
    SCALE.store(value.to_bits(), Ordering::Relaxed);
}

/// The supported native 5K path uses the virtual UI by default. The existing
/// `LARP_EXPERIMENTAL_VIRTUAL_HUD` override can explicitly enable or disable it.
/// Cache only the override: native output is selected after settings load.
pub fn virtual_hud() -> bool {
    static OVERRIDE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let value = OVERRIDE.get_or_init(|| std::env::var("LARP_EXPERIMENTAL_VIRTUAL_HUD").ok());
    virtual_hud_for(value.as_deref(), NATIVE_5K.load(Ordering::Acquire))
}

#[cfg(test)]
fn virtual_hud_said(value: Option<&str>) -> bool {
    virtual_hud_for(value, false)
}

fn virtual_hud_for(value: Option<&str>, native_5k: bool) -> bool {
    value.map_or(native_5k, |v| v.trim() == "1")
}

pub(crate) fn active() -> bool {
    !virtual_hud()
        && larp_core::NATIVE_OUTPUT.get().is_some()
        && (selected_edges() || f32::from_bits(SCALE.load(Ordering::Relaxed)) != 1.0)
}

/// Virtual dimensions used for layout. A larger virtual surface makes the
/// authored UI proportionally smaller when the title maps it to the output.
/// The centered mode uses the 16:9 authored stage, while the edge mode
/// spans the actual output aspect ratio.
pub(crate) fn virtual_size(output: (u32, u32), edges: bool, scale: f32) -> Option<(u32, u32)> {
    let (width, height) = output;
    if width == 0 || height == 0 || !scale.is_finite() || !(0.5..=1.5).contains(&scale) {
        return None;
    }
    let base_height = 2160.0_f64 / f64::from(scale);
    let base_width = if edges {
        base_height * f64::from(width) / f64::from(height)
    } else {
        base_height * 16.0 / 9.0
    };
    if base_width > 16384.0 || base_height > 16384.0 {
        return None;
    }
    Some((base_width.round() as u32, base_height.round() as u32))
}

/// Whether the screen-edge layout was selected for this run.
pub fn selected_edges() -> bool {
    placement_edges(
        PLACEMENT.load(Ordering::Relaxed),
        NATIVE_5K.load(Ordering::Acquire) && virtual_hud(),
    )
}

fn placement_edges(choice: u8, native_5k: bool) -> bool {
    match choice {
        0 => native_5k,
        2 => true,
        _ => false,
    }
}

/// Read the choices fixed for this run before title initialization.
pub fn selected_virtual_size(output: (u32, u32)) -> Option<(u32, u32)> {
    virtual_size(
        output,
        selected_edges(),
        f32::from_bits(SCALE.load(Ordering::Relaxed)),
    )
}

pub(crate) fn viewport(
    original: windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT,
    minimap: bool,
) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT> {
    if !active() { return None; }
    let &(width, height) = larp_core::NATIVE_OUTPUT.get()?;
    let (stage_width, stage_height) = virtual_size((width, height), false, 1.0)?;
    let ratio = (height as f32 * stage_width as f32) / (width as f32 * stage_height as f32);
    let scale = if minimap { f32::from_bits(SCALE.load(Ordering::Relaxed)) } else { 1.0 };
    let edges = minimap && selected_edges();
    virtual_size((width, height), edges, scale)?;
    let left = if edges { 0.0 } else { 1920.0 * (1.0 - ratio) };
    Some(windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT {
        TopLeftX: left,
        TopLeftY: 2160.0 * (1.0 - scale),
        Width: 3840.0 * ratio * scale,
        Height: 2160.0 * scale,
        ..original
    })
}


#[cfg(test)]
mod tests {
    use super::{virtual_hud_said, virtual_size};

    #[test]
    fn native_5k_defaults_respect_explicit_opt_out_and_centered_layout() {
        assert!(super::virtual_hud_for(None, true));
        assert!(!super::virtual_hud_for(Some("0"), true));
        assert!(super::virtual_hud_for(Some("1"), false));
        assert!(!super::virtual_hud_for(None, false));
        assert!(super::placement_edges(0, true));
        assert!(!super::placement_edges(1, true));
        assert!(!super::placement_edges(0, false));
        assert!(super::placement_edges(2, false));
        assert_eq!(virtual_size((5120, 2160), true, 1.0), Some((5120, 2160)));
        assert_eq!(virtual_size((5120, 2160), true, 0.75), Some((6827, 2880)));
    }

    /// cmd keeps the space in `set LARP_EXPERIMENTAL_VIRTUAL_HUD=1 && larp ...`.
    #[test]
    fn the_virtual_hud_switch_ignores_surrounding_whitespace() {
        for on in ["1", "1 ", " 1", "1\r\n"] {
            assert!(virtual_hud_said(Some(on)), "{on:?} turns it on");
        }
        for off in ["0", "", " ", "10", "on"] {
            assert!(!virtual_hud_said(Some(off)), "{off:?} leaves it off");
        }
        assert!(!virtual_hud_said(None));
    }

    #[test]
    fn virtual_dimensions_preserve_layout_across_aspects_and_scales() {
        assert_eq!(virtual_size((3440, 1440), false, 1.0), Some((3840, 2160)));
        assert_eq!(virtual_size((3440, 1440), true, 1.0), Some((5160, 2160)));
        assert_eq!(virtual_size((3440, 1440), true, 0.75), Some((6880, 2880)));
        assert_eq!(virtual_size((5120, 1440), true, 1.0), Some((7680, 2160)));
        assert_eq!(virtual_size((2560, 1440), true, 1.0), Some((3840, 2160)));
        assert_eq!(virtual_size((0, 1440), true, 1.0), None);
        assert_eq!(virtual_size((3440, 1440), true, f32::NAN), None);
        assert_eq!(virtual_size((16384, 360), true, 0.5), None);
    }
}
