//! Buffer views a translated program moves 16-bit halves through as
//! unsigned integers (`larp_shader::emit::HostShader::half_views`).
//! The translation reads and writes such a view
//! through an unsigned handle, which an unsigned 16-bit view (the title's
//! `R16G16B16A16_UINT` and `R16_UINT` buffers) carries as it is. A 16-bit
//! float or signed buffer view at such a place is shown to the program as
//! the unsigned format of the same layout ([`twin`], made in a single slot
//! of the stage's list by `crate::draw`, `table_lists`); the title's own
//! slot keeps the title's format for the programs that read it as floats.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::descriptor::View;

/// D3D12's buffer dimension, in a view description's second word (shader
/// resource and unordered access alike) and in a resource description's
/// first.
const BUFFER: u32 = 1;

/// The format of `view` if it is a typed buffer view.
fn buffer_format(view: &View) -> Option<u32> {
    match view {
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) if desc[1] == BUFFER => {
            Some(desc[0])
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER && desc[1] == BUFFER => Some(desc[0]),
        _ => None,
    }
    .filter(|&f| f != 0)
}

/// The unsigned integer format with the layout of a 16-bit float or signed
/// integer format of one, two or four channels.
fn unsigned_twin(format: u32) -> Option<u32> {
    match format {
        // R16G16B16A16_FLOAT and _SINT: R16G16B16A16_UINT.
        10 | 14 => Some(12),
        // R16G16_FLOAT and _SINT: R16G16_UINT.
        34 | 38 => Some(36),
        // R16_FLOAT and _SINT: R16_UINT.
        54 | 59 => Some(57),
        _ => None,
    }
}

/// The 16-bit unsigned formats, which carry the integers as they are.
const UNSIGNED: [u32; 3] = [12, 36, 57];

/// `view` as a program that moves halves through it is shown it: a buffer
/// view in a 16-bit float or signed format, in the unsigned format of the
/// same layout (the same elements, every 16-bit pattern read and stored as
/// it is). `None` for every other view.
pub(crate) fn twin(view: &View) -> Option<View> {
    let unsigned = unsigned_twin(buffer_format(view)?)?;
    let mut view = view.clone();
    match &mut view {
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) => {
            std::sync::Arc::make_mut(desc)[0] = unsigned;
        }
        View::Placed(_, _, desc) => std::sync::Arc::make_mut(desc)[0] = unsigned,
        _ => return None,
    }
    Some(view)
}

/// `view`, an unordered typed buffer view of a 32-bit format, as a raw view of the same
/// bytes, for a program whose every access at the place is raw
/// (`larp_shader::emit::RAW_PLACE`). `None` for every other view.
pub(crate) fn raw_twin(view: &View) -> Option<View> {
    // R32_FLOAT, R32_UINT, R32_SINT; the flags' word of an unordered buffer view.
    const FLAGS: usize = 8;
    if !matches!(buffer_format(view)?, 41..=43) {
        return None;
    }
    let mut view = view.clone();
    let desc = match &mut view {
        View::Unordered(_, _, Some(desc)) => &mut std::sync::Arc::make_mut(desc)[..],
        View::Placed(true, _, desc) => &mut std::sync::Arc::make_mut(desc)[..],
        _ => return None,
    };
    desc[0] = 39; // R32_TYPELESS
    desc[FLAGS] = 1; // D3D12_BUFFER_UAV_FLAG_RAW
    Some(view)
}

/// What a half place's view is, counted by [`looked`]: a 16-bit unsigned
/// view (used as it is), a view with an unsigned twin, or another view
/// (none at the place, or not a typed buffer view, or of another format:
/// the integers move unconverted, where the console would convert them).
pub(crate) fn looked(view: Option<&View>) -> Option<View> {
    add(N::Looked, 1);
    let format = view.and_then(buffer_format);
    #[cfg(feature = "diagnostics")]
    FORMATS[format.map_or(0, |f| f.min(255)) as usize].fetch_add(1, Relaxed);
    match format {
        Some(f) if UNSIGNED.contains(&f) => None,
        Some(f) => {
            let twin = view.and_then(twin);
            if twin.is_none() {
                add(N::Unhandled, 1);
                once(f);
            }
            twin
        }
        None => {
            if view.is_some() {
                add(N::Unhandled, 1);
                once(0);
            }
            None
        }
    }
}

/// Said once: a program moves halves through a view the integers do not
/// serve as the console's conversion would (`format` 0: not a typed buffer
/// view).
#[cold]
#[inline(never)]
fn once(format: u32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            format,
            "16-bit halves: a program moves them as unsigned integers through a view that is no 16-bit float, signed \
             or unsigned buffer view (format 0: not a typed buffer view): they are read and written unconverted, \
             where the console converts them by the view's format"
        );
    });
}

/// A translation that moves halves through table places: said once per
/// program, and counted.
pub(crate) fn translated(hash: &str, stage: &str, host: &larp_shader::emit::HostShader) {
    if host.half_views.is_empty() {
        return;
    }
    add(N::Programs, 1);
    add(N::Places, host.half_views.len() as u64);
    add(N::Accesses, u64::from(host.half_accesses));
    tracing::debug!(
        stage,
        hash,
        places = ?host.half_views,
        accesses = host.half_accesses,
        "16-bit halves: the shader moves them through table views as unsigned integers (places: root parameter, \
         dword)"
    );
}

/// Counts: since the start unless said.
#[derive(Clone, Copy)]
pub(crate) enum N {
    /// Programs translated that name half places, their places, their
    /// accesses lowered as unsigned integers.
    Programs,
    Places,
    Accesses,
    /// Per frame: stage binds of such programs, half places looked at,
    /// unsigned twins made, lists made afresh for them (not kept for other
    /// stages).
    Binds,
    Looked,
    Twins,
    Fresh,
    /// Half places whose view no integer handle serves exactly.
    Unhandled,
}
#[cfg(feature = "diagnostics")]
const COUNTS: usize = 8;
#[cfg(feature = "diagnostics")]
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
pub(crate) fn add(_n: N, _by: u64) {
    #[cfg(feature = "diagnostics")]
    COUNT[_n as usize].fetch_add(_by, Relaxed);
}

/// Half places looked at, by the format of their view (0: none, or not a
/// typed buffer view; 255: 255 and above), since the start.
#[cfg(feature = "diagnostics")]
static FORMATS: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let at = |n: N| COUNT[n as usize].load(Relaxed);
    let per_frame = |n: N| COUNT[n as usize].swap(0, Relaxed) as f64 / frames.max(1.0);
    let formats: Vec<String> = FORMATS
        .iter()
        .enumerate()
        .filter_map(|(f, n)| {
            let n = n.load(Relaxed);
            (n > 0).then(|| format!("{f}: {n}"))
        })
        .collect();
    tracing::debug!(
        "  halves through 16-bit views: programs naming half places {} ({} places, {} accesses as unsigned integers); \
         per frame: binds {:.1}, places looked at {:.1}, unsigned twins made {:.1}, lists made afresh {:.1}; views at \
         half places by format since the start (0: none or not a typed buffer view): {}; not served exactly {}",
        at(N::Programs),
        at(N::Places),
        at(N::Accesses),
        per_frame(N::Binds),
        per_frame(N::Looked),
        per_frame(N::Twins),
        per_frame(N::Fresh),
        if formats.is_empty() { "none".into() } else { formats.join(", ") },
        at(N::Unhandled),
    );
}

#[cfg(test)]
mod raw_view_tests {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::s;

    /// Every element of a `RWBuffer<uint>` of 256 takes one atomic add, through a raw handle:
    /// over the typed view the title makes, and over the raw view shown in its place.
    #[test]
    fn raw_atomics_reach_every_element_through_a_raw_view() {
        use crate::hostmem::Pool;
        let Some(host) = crate::host::host() else { return };
        const N: u32 = 256;
        const SOURCE: &str = "RWByteAddressBuffer b : register(u0); [numthreads(64,1,1)]
            void main(uint3 t : SV_DispatchThreadID) { b.InterlockedAdd(4 * t.x, t.x + 1); }";
        let run = |raw: bool| -> usize {
            let bytes = u64::from(N) * 4;
            let buffer = host.uav_buffer(Pool::ReadBack, bytes).unwrap();
            let back = host.read_back_buffer(Pool::ReadBack, bytes).unwrap();
            // SAFETY: live objects of one device; the descriptions live through the calls.
            unsafe {
                let range = D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                };
                let param = D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                };
                let root = crate::host::root_signature_from_params(&host.device, &[param]).unwrap();
                let mut code: Option<ID3DBlob> = None;
                D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), s!("t"), None, None, s!("main"), s!("cs_5_0"), 0, 0, &mut code, None)
                    .unwrap();
                let code = code.unwrap();
                let pso: ID3D12PipelineState = host
                    .device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.GetBufferPointer(), BytecodeLength: code.GetBufferSize() },
                        ..Default::default()
                    })
                    .unwrap();
                let heap: ID3D12DescriptorHeap = host
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .unwrap();
                let mut words = [42u32, 1, 0, 0, N, 0, 0, 0, 0, 0];
                if raw {
                    (words[0], words[8]) = (39, 1);
                }
                let desc: D3D12_UNORDERED_ACCESS_VIEW_DESC = std::mem::transmute(words);
                host.device.CreateUnorderedAccessView(&buffer, None::<&ID3D12Resource>, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart());
                let list = host.new_list().unwrap();
                list.mark_work();
                let l = &list.list;
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                l.SetComputeRootSignature(&root);
                l.SetPipelineState(&pso);
                l.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
                l.Dispatch(N / 64, 1, 1);
                crate::barriers::sync_wait(&list);
                l.CopyBufferRegion(&back, 0, &buffer, 0, bytes);
                list.close();
                host.execute(&[&list]);
                let mut data = std::ptr::null_mut();
                back.Map(0, None, Some(&mut data)).unwrap();
                let words = std::slice::from_raw_parts(data.cast::<u32>(), N as usize).to_vec();
                back.Unmap(0, None);
                words.iter().enumerate().filter(|&(i, &w)| w == i as u32 + 1).count()
            }
        };
        let (typed, raw) = (run(false), run(true));
        eprintln!("elements reached: {typed} of {N} through the typed view, {raw} through the raw one");
        assert_eq!(raw, N as usize);
    }
}
