//! Two of AMD FSR Frame Generation's passes optionally replaced at `CreateComputePipelineState`
//! during context creation, to prevent car/shadow ghosting (`LARP_FG_CAR_FIX=1`, opt-in)
//! and optional screen-edge smearing (`LARP_FG_EDGE_FIX=1`, opt-in).
//!
//! Ported from LarpCity's `fgcar/swap.rs` (GPL-3.0-or-later, by c0ldpiston and P2xe1)
//! via Hustler PC (`between_passes.rs`).

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, Interface};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

const DISOCCLUSION: [u128; 8] = [
    0x65ea28952e20124c42d0b201d611f697,
    0x69066bbea278225532180a1ba949bc87,
    0x5083f9e65fa2b31cbfd747e42eac194a,
    0x965cde2b6e2c1a2c8ed242273a8d0c3e,
    0x6c946cbe30564cf4b25f560b8d1b24ff,
    0xaacc252bfd9144d0c612990c36bc794b,
    0xb6f7960897972fe0b433c3bade10d412,
    0x40500befd1463504f09f589f7c3f93de,
];

const INTERPOLATION: [u128; 4] = [
    0x42087d2125b40d15faf70440a3b81524,
    0xb95690a05f2a575a6b8dc591b5f24ee4,
    0x857e089c7bff8ca919a3ef6d20f5458c,
    0x28d8b64d8cde6d69353fda45537b1c44,
];

const HIDDEN: &[u8] = include_bytes!("shaders/between_disocclusion.dxil");
const HIDDEN_INVERTED: &[u8] = include_bytes!("shaders/between_disocclusion_inverted.dxil");
const MIXED: &[u8] = include_bytes!("shaders/between_interpolation.dxil");
const MIXED_PLAIN: &[u8] = include_bytes!("shaders/between_interpolation_no_edge.dxil");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Wanted {
    pub(super) car: bool,
    pub(super) edge: bool,
}

fn env_on(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "on" | "true" | "yes" => true,
            "0" | "off" | "false" | "no" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

pub(super) fn wanted() -> Wanted {
    static ASKED: OnceLock<Wanted> = OnceLock::new();
    *ASKED.get_or_init(|| Wanted {
        car: env_on("LARP_FG_CAR_FIX", false),
        edge: env_on("LARP_FG_EDGE_FIX", false),
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Ours {
    pub(super) hidden: bool,
    pub(super) mixed: bool,
}

impl Ours {
    pub(super) fn car(self) -> bool {
        self.hidden && self.mixed
    }
}

#[derive(Clone, Copy)]
struct Making {
    inverted: bool,
    wanted: Wanted,
    ours: Ours,
}

thread_local! {
    static MAKING: Cell<Option<Making>> = const { Cell::new(None) };
}

type Create = unsafe extern "system" fn(
    *mut c_void,
    *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;

static THEIRS: AtomicUsize = AtomicUsize::new(0);

fn checksum(code: &[u8]) -> Option<u128> {
    let sum: [u8; 16] = code.get(4..20)?.try_into().ok()?;
    code.starts_with(b"DXBC").then(|| u128::from_be_bytes(sum))
}

fn ours_for(sum: u128, inverted: bool, wanted: Wanted) -> Option<(&'static [u8], Ours)> {
    if wanted.car && DISOCCLUSION.contains(&sum) {
        Some((
            if inverted { HIDDEN_INVERTED } else { HIDDEN },
            Ours { hidden: true, mixed: false },
        ))
    } else if (wanted.car || wanted.edge) && INTERPOLATION.contains(&sum) {
        Some((
            if wanted.edge { MIXED } else { MIXED_PLAIN },
            Ours { hidden: false, mixed: true },
        ))
    } else {
        None
    }
}

struct Method(*mut usize);

impl Method {
    fn of(device: &ID3D12Device) -> Method {
        // SAFETY: COM interface begins with vtable pointer; field address only.
        unsafe {
            Method(
                (&raw mut (*(*(device.as_raw() as *const *mut ID3D12Device_Vtbl)))
                    .CreateComputePipelineState)
                    .cast(),
            )
        }
    }

    fn now(&self) -> usize {
        unsafe { AtomicUsize::from_ptr(self.0) }.load(SeqCst)
    }

    fn set(&self, to: usize) -> Result<(), String> {
        let mut was: u32 = 0;
        unsafe {
            if VirtualProtect(
                self.0.cast(),
                size_of::<usize>(),
                PAGE_READWRITE,
                &mut was,
            ) == 0
            {
                return Err("device vtable: VirtualProtect failed".to_owned());
            }
            AtomicUsize::from_ptr(self.0).store(to, SeqCst);
            let mut dummy: u32 = 0;
            let _ = VirtualProtect(self.0.cast(), size_of::<usize>(), was, &mut dummy);
        }
        Ok(())
    }
}

pub(super) fn making<T>(
    device: &ID3D12Device,
    inverted: bool,
    wanted: Wanted,
    make: impl FnOnce() -> T,
) -> (T, Ours) {
    struct Back(Method, usize);
    impl Drop for Back {
        fn drop(&mut self) {
            MAKING.with(|m| m.set(None));
            if let Err(why) = self.0.set(self.1) {
                tracing::warn!("FSR FG car-fix vtable restore: {why}");
            }
        }
    }
    if wanted == Wanted::default() {
        return (make(), Ours::default());
    }
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let method = Method::of(device);
    let theirs = method.now();
    THEIRS.store(theirs, SeqCst);
    let hook: Create = create;
    if let Err(why) = method.set(hook as usize) {
        tracing::warn!("FSR FG car-fix: AMD passes stay as-is: {why}");
        return (make(), Ours::default());
    }
    let back = Back(method, theirs);
    MAKING.with(|m| m.set(Some(Making { inverted, wanted, ours: Ours::default() })));
    let made = make();
    let ours = MAKING.with(Cell::get).map_or(Ours::default(), |m| m.ours);
    drop(back);
    (made, ours)
}

unsafe extern "system" fn create(
    this: *mut c_void,
    desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let theirs = unsafe { std::mem::transmute::<usize, Create>(THEIRS.load(SeqCst)) };
    unsafe {
        let making = MAKING.with(Cell::get);
        let found = making.zip(desc.as_ref()).and_then(|(m, desc)| {
            let (at, bytes) = (desc.CS.pShaderBytecode.cast::<u8>(), desc.CS.BytecodeLength);
            (!at.is_null() && bytes >= 20)
                .then(|| std::slice::from_raw_parts(at, 20))
                .and_then(checksum)
                .and_then(|sum| ours_for(sum, m.inverted, m.wanted))
        });
        let (Some(making), Some((code, which))) = (making, found) else {
            return theirs(this, desc, iid, out);
        };
        let mut with_ours = ManuallyDrop::new(desc.read());
        with_ours.CS = D3D12_SHADER_BYTECODE {
            pShaderBytecode: code.as_ptr().cast(),
            BytecodeLength: code.len(),
        };
        let answer = theirs(this, &*with_ours, iid, out);
        if answer.is_err() {
            tracing::warn!(
                "FSR FG car-fix: driver refused shader ({which:?}, {answer:?}); falling back to AMD"
            );
            return theirs(this, desc, iid, out);
        }
        let ours = Ours {
            hidden: making.ours.hidden || which.hidden,
            mixed: making.ours.mixed || which.mixed,
        };
        MAKING.with(|m| m.set(Some(Making { ours, ..making })));
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: Wanted = Wanted { car: true, edge: false };
    const EDGE: Wanted = Wanted { car: false, edge: true };
    const BOTH: Wanted = Wanted { car: true, edge: true };

    #[test]
    fn ours_are_signed_programs() {
        for code in [HIDDEN, HIDDEN_INVERTED, MIXED, MIXED_PLAIN] {
            assert_eq!(u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize, code.len());
            assert!(checksum(code).is_some_and(|sum| sum != 0));
        }
        assert_eq!(checksum(b"DXBC"), None);
        assert_eq!(checksum(&[7; 32]), None);
    }

    #[test]
    fn a_pass_is_ours_only_where_it_is_wanted() {
        let ours = |sum, inverted, wanted| {
            ours_for(sum, inverted, wanted).map(|(code, which)| (checksum(code), which.hidden))
        };
        let (hidden, mixed) = (DISOCCLUSION[3], INTERPOLATION[2]);
        assert_eq!(ours(hidden, true, CAR), Some((checksum(HIDDEN_INVERTED), true)));
        assert_eq!(ours(hidden, false, BOTH), Some((checksum(HIDDEN), true)));
        assert_eq!(ours(hidden, false, EDGE), None);
        assert_eq!(ours(mixed, true, CAR), Some((checksum(MIXED_PLAIN), false)));
        assert_eq!(ours(mixed, true, EDGE), Some((checksum(MIXED), false)));
        assert_eq!(ours(mixed, false, BOTH), Some((checksum(MIXED), false)));
        assert_eq!(ours(mixed, false, Wanted::default()), None);
        assert_eq!(ours(0x1234, false, BOTH), None);
    }

    #[test]
    fn as_it_comes_passes_are_opt_in_by_default() {
        assert_eq!(wanted(), Wanted::default());
    }

    #[test]
    fn the_car_needs_both_passes() {
        let ours = |hidden, mixed| Ours { hidden, mixed }.car();
        assert_eq!(
            [ours(true, true), ours(true, false), ours(false, true), ours(false, false)],
            [true, false, false, false]
        );
    }
}
