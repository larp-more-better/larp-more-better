//! DLSS-G's bidirectional distortion field for a turn about the camera's centre: it tells the
//! generator how far the warp moved each pixel of the picture away from the depth and motion vectors.
//! Adapted from tomk134/vodka-fw, fw4, via vodka v0.9.0 (GPL-3.0-or-later).
//! Without a translation the two clip transforms give both mappings at any depth.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::{self, transition};

pub(crate) const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

// Streamline's ProgrammingGuideDLSS_G (5.1, 5.4): signed offsets in normalized UV space.
const SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    row_major float4x4 target_to_rendered;
    row_major float4x4 rendered_to_target;
    uint2 size;
};
RWTexture2D<float4> field : register(u0);

float2 offsetUV(float4 clip, float2 uv) {
    return (clip.xy / clip.w) * float2(0.5, -0.5) + 0.5 - uv;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= size.x || id.y >= size.y) return;
    float2 uv = (float2(id.xy) + 0.5) / float2(size);
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    field[id.xy] = float4(offsetUV(mul(clip, target_to_rendered), uv), offsetUV(mul(clip, rendered_to_target), uv));
}
"#;

pub(super) type Clip = [[f32; 4]; 4];

#[repr(C)]
struct Constants {
    target_to_rendered: Clip,
    rendered_to_target: Clip,
    size: [u32; 2],
}

const WORDS: u32 = (size_of::<Constants>() / 4) as u32;

/// Whether `m` maps the whole screen to finite places a half float holds: x/w and y/w have their
/// extremes at the corners as long as w stays positive.
fn projects(m: &Clip) -> bool {
    [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)].into_iter().all(|(x, y): (f32, f32)| {
        let at = |i: usize| x * m[0][i] + y * m[1][i] + m[3][i];
        let w = at(3);
        w.is_finite() && w > 1e-6 && [0, 1].into_iter().all(|i| (at(i) / w).abs() <= 65504.0)
    })
}

pub(crate) struct Field {
    pub(crate) texture: ID3D12Resource,
    pub(crate) size: [u32; 2],
    heap: ID3D12DescriptorHeap,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

impl Field {
    pub(super) fn new(device: &ID3D12Device, window: [u32; 2]) -> Option<Self> {
        let size = window.map(|n| n.div_ceil(2));
        let texture = super::texture(size, FORMAT, true, REST)?;
        let range =
            D3D12_DESCRIPTOR_RANGE { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, ..Default::default() };
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let root = host::root_signature_from_params(device, &[host::root_param_constants(0, WORDS), table]).ok()?;
        let code = host::compile(SOURCE, s!("main"), s!("cs_5_1")).ok()?;
        // SAFETY: the bytecode, root signature and texture outlive the calls; the one descriptor matches the texture.
        unsafe {
            let pipeline = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .ok()?;
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: FORMAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            device.CreateUnorderedAccessView(&texture, None, Some(&view), heap.GetCPUDescriptorHandleForHeapStart());
            Some(Self { texture, size, heap, root, pipeline })
        }
    }

    /// Writes the field of a warp by `turn` (target to rendered, rendered to target), the zero one
    /// without. False, with nothing recorded, for a turn no field holds.
    pub(super) fn record(&self, list: &ID3D12GraphicsCommandList, turn: Option<[Clip; 2]>) -> bool {
        let [target_to_rendered, rendered_to_target] = turn.unwrap_or([super::pose::IDENTITY; 2]);
        if !projects(&target_to_rendered) || !projects(&rendered_to_target) {
            return false;
        }
        let constants = Constants { target_to_rendered, rendered_to_target, size: self.size };
        // SAFETY: the presenter's open list; root constants are copied by value.
        unsafe {
            list.ResourceBarrier(&[transition(&self.texture, REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetComputeRoot32BitConstants(0, WORDS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, self.heap.GetGPUDescriptorHandleForHeapStart());
            list.SetPipelineState(&self.pipeline);
            list.Dispatch(self.size[0].div_ceil(8), self.size[1].div_ceil(8), 1);
            list.ResourceBarrier(&[transition(&self.texture, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST)]);
        }
        true
    }
}

#[cfg(test)]
#[test]
fn a_field_takes_small_turns_and_refuses_a_pole() {
    let mut turned = super::pose::IDENTITY;
    assert!(projects(&turned));
    // A quarter turn puts part of the screen behind the camera.
    turned[0][3] = 2.0;
    assert!(!projects(&turned));
    turned = super::pose::IDENTITY;
    turned[3][0] = f32::NAN;
    assert!(!projects(&turned));
}
