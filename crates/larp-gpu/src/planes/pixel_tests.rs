//! The plane shader's colour changes, drawn on WARP and read back.

use super::*;
use crate::host::transition;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
use windows::core::Interface;

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;

/// A WARP device with a pass of its own: the process-wide one belongs to the
/// real presenter.
struct Bench {
    device: ID3D12Device,
    pass: Pass,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    rtvs: ID3D12DescriptorHeap,
    signal: std::cell::Cell<u64>,
}

impl Bench {
    fn new() -> windows::core::Result<Bench> {
        // SAFETY: plain creation calls.
        unsafe {
            let adapter = CreateDXGIFactory1::<IDXGIFactory4>()?.EnumWarpAdapter::<IDXGIAdapter>()?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device = device.expect("a WARP device");
            Ok(Bench {
                pass: Pass::new(&device)?,
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                rtvs: device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })?,
                device,
                signal: std::cell::Cell::new(0),
            })
        }
    }

    fn resource(
        &self,
        heap: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
    ) -> windows::core::Result<ID3D12Resource> {
        let mut made = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        // SAFETY: plain creation.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)? };
        Ok(made.expect("a resource"))
    }

    /// What one pixel of `source` becomes through the pass. The float target
    /// keeps quantization out of the comparison.
    fn pixel(&self, source: [f32; 4], blend: bool, colours: Colours) -> windows::core::Result<[f32; 4]> {
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
        let one = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let plane = self.resource(D3D12_HEAP_TYPE_DEFAULT, &one, rt)?;
        let back = self.resource(D3D12_HEAP_TYPE_DEFAULT, &one, rt)?;
        let bytes = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Format: DXGI_FORMAT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..one
        };
        let readback = self.resource(D3D12_HEAP_TYPE_READBACK, &bytes, D3D12_RESOURCE_STATE_COPY_DEST)?;
        // SAFETY: every object lives through the blocking fence wait.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None)?;
            let rtv = self.rtvs.GetCPUDescriptorHandleForHeapStart();
            self.device.CreateRenderTargetView(&plane, None, rtv);
            list.ClearRenderTargetView(rtv, &source, None);
            list.ResourceBarrier(&[transition(&plane, rt, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
            self.device.CreateRenderTargetView(&back, None, rtv);
            list.ClearRenderTargetView(rtv, &[0.0; 4], None);
            let pipeline = self.pass.pipeline(&self.device, FORMAT, blend).expect("a pipeline");
            draw(&self.pass, &self.device, &list, &pipeline, rtv, [1, 1], &plane, FORMAT, blend, colours);
            list.ResourceBarrier(&[transition(&back, rt, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: FORMAT,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            let signal = self.signal.get() + 1;
            self.signal.set(signal);
            self.queue.Signal(&self.fence, signal)?;
            self.fence.SetEventOnCompletion(signal, Default::default())?;
            let mut data = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut data))?;
            let result = *data.cast::<[f32; 4]>();
            readback.Unmap(0, None);
            Ok(result)
        }
    }
}

/// Encodes linear BT.709 (sRGB) or BT.2020 nits (PQ) apart from the shader.
fn encode(hdr: bool, v: f64) -> f32 {
    if hdr {
        let y = (v / 10000.0).powf(2610.0 / 16384.0);
        ((3424.0 + 2413.0 * 32.0 * y) / (4096.0 + 2392.0 * 32.0 * y)).powf(2523.0 / 32.0) as f32
    } else if v <= 0.0031308 {
        (12.92 * v) as f32
    } else {
        (1.055 * v.powf(1.0 / 2.4) - 0.055) as f32
    }
}

#[test]
fn the_colour_filter_lifts_blue_and_keeps_luminance_grey_and_pure_yellow() -> windows::core::Result<()> {
    let bench = Bench::new()?;
    for hdr in [false, true] {
        let with = |yellow_cut| Colours { exposure_mul: 1.0, yellow_cut, hdr };
        let scale = if hdr { 1000.0 } else { 1.0 };
        let warm = [encode(hdr, 0.9 * scale), encode(hdr, 0.8 * scale), encode(hdr, 0.4 * scale), 1.0];
        assert_eq!(bench.pixel(warm, false, with(0.0))?, warm, "off leaves the picture alone, HDR {hdr}");
        for kept in [[0.5, 0.5, 0.5, 1.0], [1.0, 1.0, 0.0, 1.0], [0.2, 0.4, 0.6, 1.0]] {
            assert_eq!(bench.pixel(kept, false, with(1.0))?, kept, "HDR {hdr}");
        }
        for strength in [0.25f32, 0.5, 0.75, 1.0] {
            let got = bench.pixel(warm, false, with(strength))?;
            // 30% of the blue light: the cap, below the excess of 0.4.
            let lift = 0.12 * f64::from(strength);
            let loss = lift * if hdr { 0.0593 } else { 0.0722 };
            for (channel, linear) in [0.9 - loss, 0.8 - loss, 0.4 + lift - loss].into_iter().enumerate() {
                let expected = encode(hdr, linear * scale);
                assert!(
                    (got[channel] - expected).abs() < 1e-4,
                    "HDR {hdr}, {strength}, channel {channel}: {got:?}, not {expected}"
                );
            }
            assert_eq!(got[3], 1.0);
        }
    }
    Ok(())
}
