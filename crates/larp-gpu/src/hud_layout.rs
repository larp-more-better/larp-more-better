//! Experimental minimap placement and scale, applied before HUD composition.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

static EDGES: AtomicBool = AtomicBool::new(false);
static SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LIVE: AtomicBool = AtomicBool::new(false);
static AUTO_VIRTUAL: AtomicBool = AtomicBool::new(false);
static ACTIVE_STAGE: AtomicU64 = AtomicU64::new(0);

/// Enable the virtual HUD stage automatically when the output layout needs it
/// and the user did not explicitly set `LARP_EXPERIMENTAL_VIRTUAL_HUD`.
pub fn enable_auto_virtual_hud() {
    AUTO_VIRTUAL.store(true, Ordering::Release);
}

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

pub fn ask_placement(value: f64) {
    EDGES.store(value == 1.0, Ordering::Relaxed);
}

pub fn ask_scale(value: f64) {
    let value = if value.is_finite() { value.clamp(0.5, 1.5) as f32 } else { 1.0 };
    SCALE.store(value.to_bits(), Ordering::Relaxed);
}

/// `LARP_EXPERIMENTAL_VIRTUAL_HUD=1`: the experimental virtual HUD, read
/// once for the run (`Some(true)` for `"1"`, `Some(false)` for `"0"`, else
/// `None` so an automatic native layout can opt in).
pub fn virtual_hud() -> bool {
    static EXPLICIT: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let explicit = *EXPLICIT.get_or_init(|| {
        let value = std::env::var("LARP_EXPERIMENTAL_VIRTUAL_HUD").ok();
        virtual_hud_explicit(value.as_deref())
    });
    explicit.unwrap_or_else(|| AUTO_VIRTUAL.load(Ordering::Acquire))
}

fn virtual_hud_explicit(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

pub(crate) fn active() -> bool {
    !virtual_hud()
        && larp_core::NATIVE_OUTPUT.get().is_some()
        && (EDGES.load(Ordering::Relaxed) || f32::from_bits(SCALE.load(Ordering::Relaxed)) != 1.0)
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
    let (base_width, base_height) = if u64::from(width) * 9 < u64::from(height) * 16 {
        // Taller than 16:9 (e.g. 2560x1600): allocate the full 16:10 UI/map stage.
        let base_width = 3840.0_f64 / f64::from(scale);
        let base_height = base_width * f64::from(height) / f64::from(width);
        (base_width, base_height)
    } else {
        let base_height = 2160.0_f64 / f64::from(scale);
        let base_width = if edges {
            base_height * f64::from(width) / f64::from(height)
        } else {
            base_height * 16.0 / 9.0
        };
        (base_width, base_height)
    };
    if base_width > 16384.0 || base_height > 16384.0 {
        return None;
    }
    Some((base_width.round() as u32, base_height.round() as u32))
}

/// Whether the screen-edge layout was selected for this run.
pub fn selected_edges() -> bool {
    EDGES.load(Ordering::Relaxed)
}

/// Read the choices fixed for this run before title initialization.
pub fn selected_virtual_size(output: (u32, u32)) -> Option<(u32, u32)> {
    virtual_size(
        output,
        EDGES.load(Ordering::Relaxed),
        f32::from_bits(SCALE.load(Ordering::Relaxed)),
    )
}

fn viewport_for(
    original: windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT,
    output: (u32, u32),
    minimap: bool,
    edges: bool,
    scale: f32,
) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT> {
    let (width, height) = output;
    if width == 0 || height == 0 {
        return None;
    }
    let ratio = (height as f32 * 16.0) / (width as f32 * 9.0);
    let scale = if minimap { scale } else { 1.0 };
    let edges = minimap && edges;
    virtual_size((width, height), edges, scale)?;
    if u64::from(width) * 9 < u64::from(height) * 16 {
        let h = 2160.0 * ratio * scale;
        let top = if edges {
            2160.0 * (1.0 - scale)
        } else {
            1080.0 * (1.0 - ratio) + 2160.0 * ratio * (1.0 - scale)
        };
        return Some(windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: top,
            Width: 3840.0 * scale,
            Height: h,
            ..original
        });
    }
    let left = if edges { 0.0 } else { 1920.0 * (1.0 - ratio) };
    Some(windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT {
        TopLeftX: left,
        TopLeftY: 2160.0 * (1.0 - scale),
        Width: 3840.0 * ratio * scale,
        Height: 2160.0 * scale,
        ..original
    })
}

pub(crate) fn viewport(
    original: windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT,
    minimap: bool,
) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT> {
    if !active() { return None; }
    let &(width, height) = larp_core::NATIVE_OUTPUT.get()?;
    let scale = f32::from_bits(SCALE.load(Ordering::Relaxed));
    let edges = EDGES.load(Ordering::Relaxed);
    viewport_for(original, (width, height), minimap, edges, scale)
}


#[cfg(test)]
mod tests {
    use super::{viewport_for, virtual_hud_explicit, virtual_size};

    /// cmd keeps the space in `set LARP_EXPERIMENTAL_VIRTUAL_HUD=1 && larp ...`.
    #[test]
    fn explicit_virtual_hud_env_allows_opt_in_and_opt_out() {
        for on in ["1", "1 ", " 1", "1\r\n"] {
            assert_eq!(virtual_hud_explicit(Some(on)), Some(true), "{on:?} turns it on");
        }
        assert_eq!(virtual_hud_explicit(Some("0")), Some(false));
        for unset in ["", " ", "10", "on"] {
            assert_eq!(virtual_hud_explicit(Some(unset)), None, "{unset:?} leaves auto");
        }
        assert_eq!(virtual_hud_explicit(None), None);
    }

    #[test]
    fn virtual_dimensions_preserve_layout_across_aspects_and_scales() {
        assert_eq!(virtual_size((3440, 1440), false, 1.0), Some((3840, 2160)));
        assert_eq!(virtual_size((3440, 1440), true, 1.0), Some((5160, 2160)));
        assert_eq!(virtual_size((3440, 1440), true, 0.75), Some((6880, 2880)));
        assert_eq!(virtual_size((5120, 1440), true, 1.0), Some((7680, 2160)));
        assert_eq!(virtual_size((2560, 1600), false, 1.0), Some((3840, 2400)));
        assert_eq!(virtual_size((2560, 1600), true, 1.0), Some((3840, 2400)));
        assert_eq!(virtual_size((2560, 1440), true, 1.0), Some((3840, 2160)));
        assert_eq!(virtual_size((0, 1440), true, 1.0), None);
        assert_eq!(virtual_size((3440, 1440), true, f32::NAN), None);
        assert_eq!(virtual_size((16384, 360), true, 0.5), None);
    }

    #[test]
    fn viewport_preserves_16_9_and_edges_on_16_10() {
        let orig = windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let centered = viewport_for(orig, (2560, 1600), true, false, 1.0).unwrap();
        assert_eq!(centered.TopLeftX, 0.0);
        assert!((centered.TopLeftY - (-120.0)).abs() < 0.5);
        assert_eq!(centered.Width, 3840.0);
        assert!((centered.Height - 2400.0).abs() < 0.5);

        let edged = viewport_for(orig, (2560, 1600), true, true, 1.0).unwrap();
        assert_eq!(edged.TopLeftY, 0.0);
        assert_eq!(edged.Width, 3840.0);
        assert!((edged.Height - 2400.0).abs() < 0.5);
    }
}
