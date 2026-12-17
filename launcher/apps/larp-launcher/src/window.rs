//! HWND and swap chain ownership ends before crossing the Play boundary.
use crate::gui::{Action, AppState, Input};
use anyhow::{Context, Result, ensure};
use larp_launcher::{self as core, discover};
use larp_ui::{
    primitives::{OutputSpec, SLOT_MIDDLE},
    raster::Image,
    resolve::OutputMode,
};
use larp_ui_d3d12::{
    device::{AdapterKind, Gpu},
    renderer::{Background, ExternalTarget, OneShot, UiRenderer},
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D12::*,
            Dwm::*,
            Dxgi::{Common::*, *},
            Gdi::*,
        },
        System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::WaitForSingleObject},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, Interface, PCWSTR, w},
};
use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
const WM_MOUSELEAVE: u32 = 0x02a3;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const RTV: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
const FLAGS: DXGI_SWAP_CHAIN_FLAG = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;

use larp_ui_d3d12::probe::{Offscreen, OffscreenFormat};
enum Destination {
    Window(IDXGISwapChain3),
    Headless(Offscreen, String),
}
struct Chain {
    gpu: Gpu,
    ui: UiRenderer,
    swap: Destination,
    latency: HANDLE,
    heap: ID3D12DescriptorHeap,
    cmd: OneShot,
    background: [Option<Background>; 2],
    bg_rev: u64,
    atlas: u64,
    occluded: bool,
    kind: AdapterKind,
}
impl Drop for Chain {
    fn drop(&mut self) {
        let _ = self.gpu.idle();
        if !self.latency.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.latency);
            }
        }
    }
}
impl Chain {
    fn new(hwnd: HWND, spec: OutputSpec, kind: AdapterKind, smoke: bool) -> Result<Self> {
        unsafe {
            let mut gpu = Gpu::new(kind, false)?;
            let initial = if smoke {
                OutputSpec::new(640, 400, spec.epoch.wrapping_sub(1))
            } else {
                spec
            };
            let mut ui =
                UiRenderer::new(&mut gpu, initial, Default::default(), OutputMode::SdrUnorm)?;
            if smoke {
                ensure!(ui.resize(&mut gpu, 0, 1).is_err() && ui.spec() == initial);
                ensure!(ui.resize(&mut gpu, spec.width, spec.height)? == spec);
            }
            ui.gate().publish(SLOT_MIDDLE);
            let heap = gpu.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(
                &D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                },
            )?;
            let cmd = OneShot::new(&gpu.device)?;
            cmd.list.Close()?;
            let factory: IDXGIFactory5 = CreateDXGIFactory1()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: spec.width,
                Height: spec.height,
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: FLAGS.0 as u32,
                ..Default::default()
            };
            let (swap, latency) =
                match factory.CreateSwapChainForHwnd(&gpu.queue, hwnd, &desc, None, None) {
                    Ok(obj) => {
                        let swap: IDXGISwapChain3 = obj.cast()?;
                        factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
                        swap.SetMaximumFrameLatency(1)?;
                        let latency = swap.GetFrameLatencyWaitableObject();
                        ensure!(!latency.is_invalid());
                        (Destination::Window(swap), latency)
                    }
                    Err(err) if smoke => (
                        Destination::Headless(
                            Offscreen::new(&gpu, spec.width, spec.height, OffscreenFormat::Srgb8)?,
                            format!("{:?}", err.code()),
                        ),
                        HANDLE::default(),
                    ),
                    Err(err) => return Err(err.into()),
                };
            Ok(Self {
                gpu,
                ui,
                swap,
                latency,
                heap,
                cmd,
                background: [None, None],
                bg_rev: 0,
                atlas: 0,
                occluded: false,
                kind,
            })
        }
    }
    fn draw(&mut self, a: &mut AppState, capture: bool) -> Result<Option<Image>> {
        let spec = a.packet.spec();
        unsafe {
            if spec != self.ui.spec() {
                self.gpu.idle()?;
                match &mut self.swap {
                    Destination::Window(swap) => {
                        swap.ResizeBuffers(2, spec.width, spec.height, FORMAT, FLAGS)?
                    }
                    Destination::Headless(t, _) => {
                        *t = Offscreen::new(
                            &self.gpu,
                            spec.width,
                            spec.height,
                            OffscreenFormat::Srgb8,
                        )?
                    }
                }
                ensure!(self.ui.resize(&mut self.gpu, spec.width, spec.height)? == spec);
                self.atlas = 0;
            }
            if self.bg_rev != a.bg_revision {
                self.background = [None, None];
                self.bg_rev = a.bg_revision;
            }
            let background = &mut self.background[a.home_bg as usize];
            if background.is_none() {
                *background = Some(Background::upload(&mut self.gpu, &a.backdrop)?);
            }
            let atlas = a.text.as_ref().unwrap().atlas();
            if self.atlas != atlas.revision() {
                self.ui.upload_atlas(&mut self.gpu, atlas)?;
                self.atlas = atlas.revision();
            }
            let buffer: ID3D12Resource = match &self.swap {
                Destination::Window(swap) => swap.GetBuffer(swap.GetCurrentBackBufferIndex())?,
                Destination::Headless(t, _) => t
                    .target(D3D12_RESOURCE_STATE_PRESENT, false)
                    .resource
                    .clone(),
            };
            let rtv = self.heap.GetCPUDescriptorHandleForHeapStart();
            self.gpu.device.CreateRenderTargetView(
                &buffer,
                Some(&D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: RTV,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                }),
                rtv,
            );
            let target = ExternalTarget {
                resource: &buffer,
                rtv,
                rtv_format: RTV,
                width: spec.width,
                height: spec.height,
                initial_state: D3D12_RESOURCE_STATE_PRESENT,
                final_state: D3D12_RESOURCE_STATE_PRESENT,
                supports_srv: false,
            };
            self.cmd.reset()?;
            let list = &self.cmd.list;
            if capture {
                self.ui.gate().publish(0);
                let invalid = ExternalTarget {
                    width: 1,
                    final_state: D3D12_RESOURCE_STATE_COPY_DEST,
                    ..target
                };
                ensure!(
                    self.ui
                        .record_into_target(&self.gpu, list, &a.packet, &invalid, u64::MAX)?
                        .commands
                        == 0
                );
                self.ui.gate().publish(SLOT_MIDDLE);
                ensure!(
                    self.ui
                        .record_into_target(&self.gpu, list, &a.packet, &invalid, 0)
                        .is_err()
                );
            }
            background.as_ref().unwrap().restore(list, &target)?;
            let rec = self.ui.record_into_target(
                &self.gpu,
                list,
                &a.packet,
                &target,
                self.gpu.completed()?,
            )?;
            if rec.stamp != Some(a.packet.stamp()) || rec.draws == 0 {
                if self.ui.frame().has_pending() {
                    self.ui.abandon()?;
                }
                anyhow::bail!("Rejected UI packet")
            }
            if let Err(e) = list.Close() {
                self.ui.abandon()?;
                return Err(e.into());
            }
            // From this point the allocator and upload ring belong to the queue.
            let fence = self.gpu.execute(list)?;
            self.ui.submitted(fence)?;
            self.gpu.wait(fence)?;
            let img = if capture {
                Some(target.capture_sdr(&mut self.gpu)?)
            } else {
                None
            };
            if let Destination::Window(swap) = &self.swap {
                let hr = swap.Present(1, DXGI_PRESENT(0));
                hr.ok()?;
                self.occluded = hr == DXGI_STATUS_OCCLUDED;
            }
            let (hits, mask) = self
                .ui
                .frame()
                .displayed_hits()
                .context("No displayed packet")?;
            if !self.occluded {
                a.publish(hits, mask);
            }
            Ok(img)
        }
    }
}
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
};
enum Event {
    Input(Input),
    Clear(bool),
    Activated,
    Settings,
    Dirty,
    Close,
}
thread_local! {
    static VIEW:RefCell<Weak<RefCell<View>>>=const { RefCell::new(Weak::new()) };
    static QUEUE:RefCell<VecDeque<Event>>=const{RefCell::new(VecDeque::new())};
    static HIGH:Cell<Option<u16>>=const{Cell::new(None)};
}
fn send(event: Event) {
    QUEUE.with_borrow_mut(|q| q.push_back(event));
}
fn character(unit: u16) {
    HIGH.with(|pending| {
        if (0xd800..=0xdbff).contains(&unit) {
            pending.set(Some(unit));
            return;
        }
        let lead = pending.take().filter(|_| (0xdc00..=0xdfff).contains(&unit));
        for ch in char::decode_utf16(lead.into_iter().chain([unit])).flatten() {
            if !ch.is_control() {
                send(Event::Input(Input::Char(ch)))
            }
        }
    })
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_QUERYENDSESSION | WM_ENDSESSION => {
                if let Some(v) = VIEW.with_borrow(Weak::upgrade)
                    && let Ok(mut v) = v.try_borrow_mut()
                    && v.surface.hwnd == hwnd
                    && let Err(e) = v.app.flush()
                {
                    v.app.log(&format!("Session shutdown: {e:#}"));
                }
                LRESULT(1)
            }
            WM_SIZE => {
                send(Event::Dirty);
                let current = VIEW.with_borrow(Weak::upgrade);
                if let Some(v) = current
                    && let Ok(mut v) = v.try_borrow_mut()
                    && v.surface.hwnd == hwnd
                {
                    v.render(true);
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                send(Event::Activated);
                DefWindowProcW(hwnd, msg, w, l)
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                send(Event::Settings);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = (w.0 >> 16) as i16;
                if delta != 0 {
                    send(Event::Input(Input::Key(if delta > 0 { 38 } else { 40 })))
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                send(Event::Clear(true));
                LRESULT(0)
            }
            WM_CAPTURECHANGED | WM_KILLFOCUS => {
                HIGH.with(|p| p.set(None));
                send(Event::Clear(false));
                DefWindowProcW(hwnd, msg, w, l)
            }
            WM_CHAR => {
                character(w.0 as u16);
                LRESULT(0)
            }
            WM_KEYDOWN if w.0 == 70 && GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                send(Event::Input(Input::Search));
                LRESULT(0)
            }
            WM_KEYDOWN if matches!(w.0, 8 | 9 | 13 | 27 | 37..=40) => {
                if w.0 != 13 || l.0 & (1 << 30) == 0 {
                    send(Event::Input(Input::Key(w.0 as u32)));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                let x = l.0 as i16 as f32;
                let y = (l.0 >> 16) as i16 as f32;
                match msg {
                    WM_MOUSEMOVE => {
                        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            ..Default::default()
                        });
                        send(Event::Input(Input::Move(x, y)));
                    }
                    WM_LBUTTONDOWN => {
                        SetCapture(hwnd);
                        send(Event::Input(Input::Down(x, y)));
                    }
                    _ => {
                        send(Event::Input(Input::Up(x, y)));
                        let _ = ReleaseCapture();
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                send(Event::Dirty);
                DefWindowProcW(hwnd, msg, w, l)
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(l.0 as *mut MINMAXINFO);
                let scale = GetDpiForWindow(hwnd).max(96) as i32;
                // Allow a larger client than the monitor (remote desktops can be
                // 1024x768). Keep initial placement within the work area.
                info.ptMaxTrackSize.x = info.ptMaxTrackSize.x.max(1400 * scale / 96);
                info.ptMaxTrackSize.y = info.ptMaxTrackSize.y.max(920 * scale / 96);
                info.ptMinTrackSize = POINT {
                    x: (1024 * scale / 96).min(GetSystemMetrics(SM_CXSCREEN)),
                    y: (680 * scale / 96).min(GetSystemMetrics(SM_CYSCREEN)),
                };
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = *(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CLOSE => {
                send(Event::Close);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
pub struct Surface {
    hwnd: HWND,
    chain: Option<Chain>,
    tier: u8,
    smoke: bool,
    errors: String,
    rebuilt: bool,
    logged: bool,
}
impl Drop for Surface {
    fn drop(&mut self) {
        self.chain.take();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
impl Surface {
    pub fn new(smoke: bool) -> Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = w!("LarpLauncherWindow");
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let wc = WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                lpfnWndProc: Some(proc),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let dpi = GetDpiForSystem() as i32;
            let mut r = RECT {
                right: 1280 * dpi / 96,
                bottom: 800 * dpi / 96,
                ..Default::default()
            };
            AdjustWindowRectExForDpi(
                &mut r,
                WS_OVERLAPPEDWINDOW,
                false,
                WINDOW_EX_STYLE(0),
                dpi as u32,
            )?;
            let title = HSTRING::from(larp_ui::i18n::tr("Compatibility Launcher"));
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                (r.right - r.left).min(GetSystemMetrics(SM_CXSCREEN)),
                (r.bottom - r.top).min(GetSystemMetrics(SM_CYSCREEN) - 48),
                None,
                None,
                Some(instance),
                None,
            )?;
            let dark = 1i32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const i32).cast(),
                4,
            );
            let _ = ShowWindow(hwnd, if smoke { SW_SHOWNOACTIVATE } else { SW_SHOW });
            let tier = match std::env::var("LARP_GUI_RENDERER").as_deref() {
                Ok("warp") => 1,
                Ok("soft") => 2,
                _ => 0,
            };
            Ok(Self {
                hwnd,
                chain: None,
                tier,
                smoke,
                errors: String::new(),
                rebuilt: false,
                logged: false,
            })
        }
    }
    pub fn name(&self) -> String {
        self.chain
            .as_ref()
            .map(|c| {
                format!(
                    "{:?} D3D12 / {} / {} {}",
                    c.kind,
                    c.gpu.adapter,
                    match &c.swap {
                        Destination::Window(_) => "flip-discard".into(),
                        Destination::Headless(_, e) => format!("offscreen (HWND swap {e})"),
                    },
                    self.errors
                )
            })
            .unwrap_or_else(|| format!("soft DIB {}", self.errors))
    }
    fn gpu_failure(e: &anyhow::Error) -> bool {
        e.downcast_ref::<windows::core::Error>().is_some_and(|err| {
            (err.code().0 as u32 >> 16) == 0x887a && err.code() != DXGI_ERROR_WAIT_TIMEOUT
        })
    }
    fn recover(&mut self, a: &mut AppState, e: &anyhow::Error) {
        let lost = e.downcast_ref::<windows::core::Error>().is_some_and(|err| {
            matches!(
                err.code(),
                DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
            )
        });
        let rebuild = lost && !self.rebuilt && self.tier < 2;
        let action = if rebuild {
            "rebuilding"
        } else if self.tier < 2 {
            "demoting"
        } else {
            "retrying DIB"
        };
        let msg = format!("tier {} {action}: {e:#}", self.tier);
        a.log(&msg);
        self.chain.take();
        self.logged = false;
        if self.tier < 2 {
            self.errors.push_str(&format!("{msg} "));
            self.rebuilt = rebuild;
            if !rebuild {
                self.tier += 1;
            }
        }
        a.toast(
            if rebuild {
                "Graphics device reset · Reconnecting"
            } else {
                "Display problem · Retrying with a fallback"
            }
            .into(),
            None,
        );
    }
    pub fn draw(&mut self, a: &mut AppState, capture: bool) -> Result<Option<Image>> {
        if self.smoke {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
        }
        while self.tier < 2 {
            let result = (|| -> Result<_> {
                if self.chain.is_none() {
                    self.chain = Some(Chain::new(
                        self.hwnd,
                        a.packet.spec(),
                        if self.tier == 0 {
                            AdapterKind::Hardware
                        } else {
                            AdapterKind::Warp
                        },
                        self.smoke,
                    )?);
                }
                let c = self.chain.as_mut().unwrap();
                if !c.latency.is_invalid() && !c.occluded {
                    ensure!(
                        unsafe { WaitForSingleObject(c.latency, 1000) } == WAIT_OBJECT_0,
                        "DXGI wait timeout"
                    )
                }
                c.draw(a, capture)
            })();
            match result {
                Ok(img) => {
                    if !self.logged {
                        a.log(&self.name());
                        self.logged = true;
                    }
                    return Ok(img);
                }
                Err(e) if !Self::gpu_failure(&e) => return Err(e),
                Err(e) => {
                    self.recover(a, &e);
                }
            }
        }
        if !self.logged {
            a.log(&self.name());
            self.logged = true;
        }
        let mut img = a.software();
        for pixel in img.rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2)
        }
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let (w, h) = (img.width as i32, img.height as i32);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let copied = StretchDIBits(
                dc,
                0,
                0,
                w,
                h,
                0,
                0,
                w,
                h,
                Some(img.rgba.as_ptr().cast()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            ReleaseDC(Some(self.hwnd), dc);
            ensure!(copied > 0, "DIB copy failed");
        }
        a.soft_publish();
        Ok(if capture {
            for pixel in img.rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2)
            }
            Some(img)
        } else {
            None
        })
    }
}

fn executable(hwnd: HWND) -> Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        let picker_title = HSTRING::from(larp_ui::i18n::tr("Select target executable"));
        dialog.SetTitle(PCWSTR(picker_title.as_ptr()))?;
        let filter_name = HSTRING::from(larp_ui::i18n::tr("Executables (*.exe)"));
        let spec = [windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: w!("*.exe"),
        }];
        dialog.SetFileTypes(&spec)?;
        dialog.SetDefaultExtension(w!("exe"))?;
        if let Err(e) = dialog.Show(Some(hwnd)) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(path?)))
    }
}
fn motion() -> bool {
    let mut enabled = 1i32;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut i32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    enabled == 0
}
fn handle(a: &mut AppState, hwnd: HWND, effect: Result<Action>) -> Option<Action> {
    let result = (|| -> Result<Option<Action>> {
        match effect? {
            Action::None => {}
            Action::Pick => {
                if let Some(dir) = executable(hwnd).context("Could not open file picker")? {
                    a.choose(dir)?;
                }
            }
            Action::Reveal(path) => {
                std::process::Command::new("explorer.exe")
                    .arg("/select,")
                    .arg(path)
                    .spawn()
                    .context("Could not open the report folder")?;
            }
            Action::OpenIni(path) => unsafe {
                ensure!(
                    ShellExecuteW(
                        Some(hwnd),
                        w!("open"),
                        &HSTRING::from(path.as_path()),
                        None,
                        None,
                        SW_SHOW
                    )
                    .0 as usize
                        > 32,
                    "Could not open the settings file"
                );
            },
            Action::DeveloperMode => unsafe {
                ensure!(
                    ShellExecuteW(
                        Some(hwnd),
                        w!("open"),
                        w!("ms-settings:developers"),
                        None,
                        None,
                        SW_SHOW
                    )
                    .0 as usize
                        > 32,
                    "Could not open Windows Developer Mode settings"
                );
            },
            Action::Draft(url) => unsafe {
                ensure!(
                    ShellExecuteW(
                        Some(hwnd),
                        w!("open"),
                        &HSTRING::from(url),
                        None,
                        None,
                        SW_SHOW
                    )
                    .0 as usize
                        > 32,
                    "Could not open your browser"
                );
            },
            action => {
                if action == Action::Quit {
                    a.flush()?;
                    a.closing();
                } else {
                    ensure!(!a.busy(), "Wait for the current operation");
                    a.preflight()?;
                }
                return Ok(Some(action));
            }
        }
        Ok(None)
    })();
    match result {
        Ok(action) => action,
        Err(e) => {
            a.log(&format!("Action failed: {e:#}"));
            a.toast(format!("{e:#}"), None);
            None
        }
    }
}
struct View {
    app: AppState,
    surface: Surface,
    spec: OutputSpec,
    retry: Option<Instant>,
    closing: bool,
}
impl View {
    fn dispatch(&mut self, event: Event) -> Option<Action> {
        if self.closing {
            return None;
        }
        let a = &mut self.app;
        let effect = match event {
            Event::Input(i) => a.input(i),
            Event::Activated => {
                a.refresh_developer_mode();
                return None;
            }
            Event::Settings => {
                a.refresh_developer_mode();
                a.os_reduce = motion();
                a.refresh_display(discover::hardware())
                    .map(|_| Action::None)
            }
            Event::Clear(leave) => {
                a.clear_pointer(leave);
                return None;
            }
            Event::Dirty => return None,
            Event::Close => Ok(Action::Quit),
        };
        self.finish(effect)
    }
    fn finish(&mut self, effect: Result<Action>) -> Option<Action> {
        let act = handle(&mut self.app, self.surface.hwnd, effect);
        if act == Some(Action::Quit) && self.app.busy() {
            self.closing = true;
            self.app.toast("Finishing operation…".into(), None);
            return None;
        }
        act
    }
    fn render(&mut self, dirty: bool) -> bool {
        let hwnd = self.surface.hwnd;
        if self.retry.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        let frame = (|| -> Result<bool> {
            let mut r = RECT::default();
            unsafe {
                GetClientRect(hwnd, &mut r).context("Cannot read window size")?;
                if IsIconic(hwnd).as_bool() || r.right <= 0 || r.bottom <= 0 {
                    return Ok(false);
                }
                if let Some(c) = &mut self.surface.chain
                    && c.occluded
                    && let Destination::Window(swap) = &c.swap
                {
                    let test = swap.Present(0, DXGI_PRESENT_TEST);
                    test.ok()?;
                    c.occluded = test == DXGI_STATUS_OCCLUDED;
                    if c.occluded {
                        return Ok(false);
                    }
                }
            }
            let size = (r.right as u32, r.bottom as u32);
            if size != (self.spec.width, self.spec.height) {
                self.spec = self.spec.resized(size.0, size.1);
            }
            if dirty || self.retry.is_some() || self.app.tick() {
                self.app.paint(self.spec)?;
                self.surface.draw(&mut self.app, false)?;
            }
            Ok(true)
        })();
        match frame {
            Ok(visible) => {
                self.retry = None;
                visible
            }
            Err(e) => {
                self.paint_error(e);
                false
            }
        }
    }
    fn paint_error(&mut self, e: anyhow::Error) {
        if Surface::gpu_failure(&e) {
            self.surface.recover(&mut self.app, &e);
        } else {
            self.app.log(&format!("Paint retry: {e:#}"));
        }
        self.app.toast(
            larp_ui::i18n::tf("Could not draw window · {0}", &[&format!("{e:#}")]),
            None,
        );
        self.retry = Some(Instant::now() + Duration::from_millis(250));
    }
}
fn buttons(state: &XINPUT_STATE) -> u16 {
    let pad = &state.Gamepad;
    let (x, y) = (pad.sThumbLX as i32, pad.sThumbLY as i32);
    pad.wButtons
        | if x.abs().max(y.abs()) < 12000 {
            0
        } else if x.abs() > y.abs() {
            if x < 0 { 4 } else { 8 }
        } else if y < 0 {
            2
        } else {
            1
        }
}
fn interact(root: &Path) -> Result<(Action, discover::Hardware)> {
    let mut app = AppState::open(root, core::state_dir()?.join("art"), false)?;
    app.os_reduce = motion();
    QUEUE.with_borrow_mut(VecDeque::clear);
    let surface = Surface::new(false)?;
    let hwnd = surface.hwnd;
    let state = Rc::new(RefCell::new(View {
        app,
        surface,
        spec: OutputSpec::new(0, 0, 0),
        retry: None,
        closing: false,
    }));
    VIEW.with_borrow_mut(|v| *v = Rc::downgrade(&state));
    let mut pad = 0u16;
    let mut next_pad = Instant::now();
    let mut repeat = next_pad;
    let mut dirty = true;
    let action = unsafe {
        'events: loop {
            let mut msg = MSG::default();
            for _ in 0..64 {
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                if msg.message == WM_QUIT {
                    send(Event::Close)
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let mut v = state.borrow_mut();
            while let Some(event) = QUEUE.with_borrow_mut(VecDeque::pop_front) {
                dirty = true;
                if let Some(action) = v.dispatch(event) {
                    break 'events action;
                }
            }
            let now = Instant::now();
            let active = GetForegroundWindow() == hwnd;
            if active && now >= next_pad && !v.closing {
                let mut input = XINPUT_STATE::default();
                let connected = (0..4).any(|i| XInputGetState(i, &mut input) == 0);
                let b = if connected { buttons(&input) } else { 0 };
                let mut pressed = b & !pad;
                if b & 15 != pad & 15 {
                    repeat = now + Duration::from_millis(380)
                } else if now >= repeat {
                    pressed |= b & 15;
                    repeat = now + Duration::from_millis(105)
                }
                pad = b;
                for bit in [1, 2, 4, 8, 256, 512, 4096, 8192] {
                    if pressed & bit != 0 {
                        if let Some(action) = v.dispatch(Event::Input(Input::Pad(bit))) {
                            break 'events action;
                        }
                        dirty = true;
                    }
                }
                next_pad = now + Duration::from_millis(if connected { 24 } else { 900 });
            }
            if v.app.polling() {
                let effect = v.app.poll();
                if !v.closing
                    && let Some(action) = v.finish(effect)
                {
                    break 'events action;
                }
                dirty = true;
            }
            if v.closing && !v.app.busy() {
                break 'events Action::Quit;
            }
            let visible = v.render(dirty);
            dirty = false;
            let mut wait = if !visible || v.surface.chain.as_ref().is_some_and(|c| c.occluded) {
                dirty = true;
                250
            } else if v.app.animate {
                if v.surface.tier == 0
                    && v.surface
                        .chain
                        .as_ref()
                        .is_some_and(|c| !c.latency.is_invalid())
                {
                    0
                } else {
                    16
                }
            } else if v.app.polling() {
                60
            } else if v.app.tick() {
                150
            } else {
                u32::MAX
            };
            if active {
                wait = wait.min(
                    next_pad
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u32
                        + 1,
                )
            }
            drop(v);
            if QUEUE.with_borrow(VecDeque::is_empty) {
                MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    };
    VIEW.with_borrow_mut(|v| *v = Weak::new());
    let hw = state.borrow().app.hw.clone();
    drop(state);
    Ok((action, hw))
}
fn handoff(root: &Path, hw: &discover::Hardware) -> Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    Ok(std::process::Command::new(exe)
        .args(["--play", "--hardware"])
        .arg(serde_json::to_string(hw)?)
        .current_dir(root)
        .spawn()?)
}
pub fn run(root: &Path) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = interact(root);
    unsafe { CoUninitialize() }
    let (action, hw) = result?;
    if action == Action::Play {
        let child = handoff(root, &hw).context(crate::GameStart)?;
        drop(child);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread::sleep};
    use windows::Win32::System::{ProcessStatus::*, Threading::*};
    #[test]
    fn stick_deadzone() {
        let mut s = XINPUT_STATE::default();
        s.Gamepad.sThumbLX = 8000;
        assert_eq!(buttons(&s), 0);
        s.Gamepad.sThumbLY = i16::MIN;
        assert_eq!(buttons(&s), 2);
        s.Gamepad.sThumbLX = 20000;
        s.Gamepad.sThumbLY = 3000;
        assert_eq!(buttons(&s), 8);
    }
    #[test]
    fn wndproc_and_recovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let app = AppState::open(tmp.path(), tmp.path().join("art"), false)?;
        let surface = Surface::new(true)?;
        let hwnd = surface.hwnd;
        let mut v = View {
            app,
            surface,
            spec: OutputSpec::new(0, 0, 0),
            retry: None,
            closing: false,
        };
        QUEUE.with_borrow_mut(VecDeque::clear);
        unsafe {
            for (msg, w) in [
                (WM_SIZE, 0),
                (WM_SETTINGCHANGE, 0),
                (WM_DISPLAYCHANGE, 0),
                (WM_MOUSEWHEEL, 120 << 16),
                (WM_MOUSELEAVE, 0),
                (WM_CAPTURECHANGED, 0),
                (WM_KILLFOCUS, 0),
                (WM_CHAR, 0xd83d),
                (WM_CHAR, 0xde80),
            ] {
                SendMessageW(hwnd, msg, Some(WPARAM(w)), None);
            }
        }
        let events = QUEUE.with_borrow_mut(std::mem::take);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Input(Input::Char('🚀'))))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Input(Input::Key(38))))
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Settings))
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Clear(_)))
                .count(),
            3
        );
        for e in events {
            assert!(v.dispatch(e).is_none())
        }
        assert!(
            v.finish(Err(anyhow::anyhow!("Browser unavailable")))
                .is_none()
        );
        assert!(v.app.tick());
        v.surface.tier = 0;
        for expected in [0, 1] {
            v.paint_error(windows::core::Error::from(DXGI_ERROR_DEVICE_RESET).into());
            assert_eq!(v.surface.tier, expected);
        }
        v.paint_error(anyhow::anyhow!("Paint failed"));
        v.paint_error(anyhow::anyhow!("DXGI wait timeout"));
        assert!(v.app.tick() && v.surface.tier == 1);
        assert!(fs::read_to_string(tmp.path().join("logs/launcher.log"))?.contains("Paint failed"));
        assert_eq!(v.dispatch(Event::Close), Some(Action::Quit));
        Ok(())
    }
    #[test]
    fn paint_errors_keep_tier() {
        assert!(!Surface::gpu_failure(&anyhow::anyhow!(
            "Rejected UI packet"
        )));
        assert!(!Surface::gpu_failure(
            &windows::core::Error::from(DXGI_ERROR_WAIT_TIMEOUT).into()
        ));
        assert!(Surface::gpu_failure(
            &windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED).into()
        ));
    }
    #[test]
    #[ignore = "requires isolated output of tools/play-fixture.sh in LARP_SIGNED_ROOT"]
    fn signed_play_handoff() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("LARP_SIGNED_ROOT").context("signed fixture")?);
        ensure!(
            root.join("launcher-manifest.json.sig").is_file()
                && root.join("title.exe").metadata()?.len() == 0
        );
        fs::write(root.join("game-dir.txt"), root.to_str().unwrap())?;
        let marker = root.join("logs/child-started");
        if marker.exists() {
            fs::remove_file(&marker)?;
        }
        let mut gui = std::process::Command::new(root.join("larp-launcher.exe"))
            .current_dir(&root)
            .env("LARP_TEST_REMOVE", "old")
            .env("LARP_TEXTURE_BIAS", "0.75")
            .env("LARP_CORES", "title")
            .env("LARP_UNKNOWN_PARENT", "old")
            .spawn()?;
        let start = Instant::now();
        let window = loop {
            ensure!(start.elapsed().as_secs() < 15, "No launcher window");
            if let Ok(hwnd) = unsafe { FindWindowW(w!("LarpLauncherWindow"), None) } {
                let mut pid = 0;
                unsafe {
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                }
                if pid == gui.id() {
                    break hwnd;
                }
            }
            sleep(Duration::from_millis(50));
        };
        sleep(Duration::from_millis(1100));
        unsafe {
            for (w, h) in [(1280, 800), (1024, 680)] {
                let mut r = RECT {
                    right: w,
                    bottom: h,
                    ..Default::default()
                };
                AdjustWindowRectExForDpi(
                    &mut r,
                    WS_OVERLAPPEDWINDOW,
                    false,
                    WINDOW_EX_STYLE(0),
                    GetDpiForWindow(window),
                )?;
                SetWindowPos(
                    window,
                    None,
                    0,
                    0,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
                sleep(Duration::from_millis(500));
                GetClientRect(window, &mut r)?;
                println!("client {}x{}", r.right, r.bottom);
                ensure!(
                    (r.right, r.bottom) == (w, h),
                    "client {}x{}",
                    r.right,
                    r.bottom
                );
            }
            for (msg, w) in [
                (WM_MOUSEWHEEL, 120 << 16),
                (WM_MOUSELEAVE, 0),
                (WM_CHAR, 0xd83d),
                (WM_CHAR, 0xde80),
                (WM_MOUSEWHEEL, 0xff88 << 16),
            ] {
                PostMessageW(Some(window), msg, WPARAM(w), LPARAM(0))?;
            }
            sleep(Duration::from_millis(300));
            for msg in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
                PostMessageW(Some(window), msg, WPARAM(0), LPARAM((354 << 16) | 158))?;
            }
        }
        while gui.try_wait()?.is_none() {
            if start.elapsed().as_secs() > 24 {
                unsafe {
                    let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                anyhow::bail!("GUI failed to hand off")
            }
            sleep(Duration::from_millis(25))
        }
        ensure!(gui.wait()?.success());
        let mut sys = sysinfo::System::new();
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        let supervisor = sys
            .processes()
            .values()
            .find(|p| {
                p.parent().is_some_and(|id| id.as_u32() == gui.id())
                    && p.name().eq_ignore_ascii_case("larp-launcher.exe")
            })
            .context("missing --play child")?;
        while !marker.is_file() {
            ensure!(start.elapsed().as_secs() < 30, "mock game never started");
            sleep(Duration::from_millis(25));
        }
        sleep(Duration::from_millis(350));
        let child_env = fs::read_to_string(&marker)?;
        ensure!(child_env.lines().any(|s| s == "bias=0.75"));
        ensure!(child_env.lines().any(|s| s == "cores=title"));
        unsafe {
            let p = OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
                false,
                supervisor.pid().as_u32(),
            )?;
            let mut modules = [HMODULE::default(); 1024];
            let mut bytes = 0;
            EnumProcessModules(
                p,
                modules.as_mut_ptr(),
                size_of_val(&modules) as u32,
                &mut bytes,
            )?;
            ensure!(bytes > 0 && bytes as usize <= size_of_val(&modules));
            let mut forbidden = vec![];
            for &m in modules.iter().take(bytes as usize / size_of::<HMODULE>()) {
                let mut name = [0u16; 512];
                let n = GetModuleBaseNameW(p, Some(m), &mut name);
                ensure!(n > 0);
                let name = String::from_utf16_lossy(&name[..n as usize]).to_ascii_lowercase();
                if [
                    "d3d12",
                    "dxgi",
                    "nvwgf2umx",
                    "nvldumdx",
                    "xinput",
                    "amdxx",
                    "atidxx",
                    "igd12",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                {
                    forbidden.push(name)
                }
            }
            let cpu = || -> Result<u64> {
                let mut times = [FILETIME::default(); 4];
                GetProcessTimes(
                    p,
                    &mut times[0],
                    &mut times[1],
                    &mut times[2],
                    &mut times[3],
                )?;
                Ok(times[2..]
                    .iter()
                    .map(|f| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64)
                    .sum())
            };
            let mut info = PROCESS_MEMORY_COUNTERS::default();
            GetProcessMemoryInfo(p, &mut info, size_of::<PROCESS_MEMORY_COUNTERS>() as u32)?;
            let rss = info.WorkingSetSize;
            let t = cpu()?;
            sleep(Duration::from_millis(1500));
            let delta = cpu()? - t;
            ensure!(WaitForSingleObject(p, 0) == WAIT_TIMEOUT);
            ensure!(WaitForSingleObject(p, 12000) == WAIT_OBJECT_0);
            let mut code = 0;
            GetExitCodeProcess(p, &mut code)?;
            CloseHandle(p)?;
            println!(
                "GUI {} exited, --play {} modules={} forbidden={forbidden:?} working_set={rss} CPU_100ns={delta} elapsed=1500ms exit={code}",
                gui.id(),
                supervisor.pid(),
                bytes as usize / size_of::<HMODULE>()
            );
            ensure!(forbidden.is_empty() && rss <= 3 * 1024 * 1024 && delta == 0 && code == 37);
        }
        Ok(())
    }
}
