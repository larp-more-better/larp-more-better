//! Where the player's car is in a frame, for AMD FSR frame generation ([`super::passes`]).
//!
//! Ported from LarpCity's `fgcar/mask.rs` (GPL-3.0-or-later, by c0ldpiston and P2xe1)
//! via Hustler PC (`between_car.rs`).

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const CODE: [&[u8]; 7] = [
    include_bytes!("shaders/between_car_0.dxil"),
    include_bytes!("shaders/between_car_1.dxil"),
    include_bytes!("shaders/between_car_2.dxil"),
    include_bytes!("shaders/between_car_3.dxil"),
    include_bytes!("shaders/between_car_4.dxil"),
    include_bytes!("shaders/between_car_5.dxil"),
    include_bytes!("shaders/between_car_6.dxil"),
];

const NEAREST: usize = 0;
const MARK: usize = 1;
const ROWS: usize = 2;
const COLUMNS: usize = 3;
const FIELD: usize = 4;
const BOX: usize = 5;
const UNDER: usize = 6;

const SPREADS: usize = 4;
const LONGEST: u32 = 4096;
const VIEWS: u32 = 8;
const FRAMES: u32 = 16;

const VEHICLE: u32 = 0x40;
const BODY: [u32; 2] = [0x43, 0x42];

const LARGE_MOTION: u32 = 1 << 1;
pub(super) const INVERTED: u32 = 1 << 3;

#[repr(C)]
struct Settings {
    render: [u32; 2],
    motion_size: [u32; 2],
    motion_scale: [f32; 2],
    vehicle: u32,
    body: [u32; 2],
    inverted: u32,
    before: u32,
    unit: f32,
    zone: f32,
    zoom: f32,
}
const WORDS: u32 = (size_of::<Settings>() / 4) as u32;
const _: () = assert!(WORDS == 14);

pub(super) struct Of<'a> {
    pub(super) depth: &'a ID3D12Resource,
    pub(super) motion: &'a ID3D12Resource,
    pub(super) render: [u32; 2],
    pub(super) motion_scale: [f32; 2],
    pub(super) flags: u32,
    pub(super) angle: f32,
    pub(super) reset: bool,
}

fn unit([width, height]: [u32; 2]) -> f32 {
    0.49 / width.max(height).max(1) as f32
}

fn zoom(before: Option<f32>, now: f32) -> f32 {
    before
        .filter(|_| sound(now))
        .map_or(1.0, |before| ((before / 2.0).tan() / (now / 2.0).tan()).clamp(0.9, 1.1))
}

fn sound(angle: f32) -> bool {
    angle > 0.01 && angle < 3.1
}

fn planes(format: DXGI_FORMAT) -> Option<[DXGI_FORMAT; 2]> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => Some([
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
        ]),
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            Some([DXGI_FORMAT_R24_UNORM_X8_TYPELESS, DXGI_FORMAT_X24_TYPELESS_G8_UINT])
        }
        _ => None,
    }
}

fn motion(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        _ => None,
    }
}

fn texture_of_ours(
    device: &ID3D12Device,
    [width, height]: [u32; 2],
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: plain committed default-heap texture creation.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut resource,
        )
    }
    .map_err(|e| format!("fgcar texture {width}x{height}: {e}"))?;
    resource.ok_or_else(|| "fgcar texture: null resource".to_owned())
}

unsafe fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    unsafe { list.ResourceBarrier(&[crate::host::transition(resource, before, after)]) };
}

unsafe fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let b = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    };
    unsafe { list.ResourceBarrier(&[b]) };
}

struct Textures {
    size: [u32; 2],
    marks: [ID3D12Resource; 2],
    nearest: ID3D12Resource,
    edges: ID3D12Resource,
    field: ID3D12Resource,
}

impl Textures {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Textures, String> {
        if size.iter().any(|&s| s == 0 || s > LONGEST) {
            return Err(format!("fgcar: unsupported frame size {size:?}"));
        }
        let one = |sz, fmt| {
            texture_of_ours(device, sz, fmt, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        };
        let words = DXGI_FORMAT_R32_UINT;
        Ok(Textures {
            size,
            marks: [one(size, words)?, one(size, words)?],
            nearest: one([size[0].max(size[1]), 3], words)?,
            edges: one([8, 1], words)?,
            field: one(size, DXGI_FORMAT_R16G16_FLOAT)?,
        })
    }
}

pub(super) struct Car {
    signature: ID3D12RootSignature,
    states: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    step: u32,
    textures: Option<Textures>,
    gone: Vec<(u32, Textures)>,
    frame: u32,
    before: bool,
    angle: Option<f32>,
}

// SAFETY: D3D12 objects are free-threaded; Car is used under Context's Mutex.
unsafe impl Send for Car {}

impl Car {
    pub(super) fn new(device: &ID3D12Device) -> Result<Car, String> {
        unsafe {
            let signature: ID3D12RootSignature = device
                .CreateRootSignature(0, CODE[0])
                .map_err(|e| format!("fgcar root signature: {e}"))?;
            let state = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(|e| format!("fgcar pipeline: {e}"))
            };
            let states = CODE.iter().map(|code| state(code)).collect::<Result<Vec<_>, _>>()?;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS * FRAMES,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            let views = device
                .CreateDescriptorHeap(&desc)
                .map_err(|e| format!("fgcar views: {e}"))?;
            let step = device.GetDescriptorHandleIncrementSize(kind);
            Ok(Car {
                signature,
                states,
                views,
                step,
                textures: None,
                gone: Vec::new(),
                frame: 0,
                before: false,
                angle: None,
            })
        }
    }

    pub(super) unsafe fn find(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        of: &Of,
    ) -> Result<ID3D12Resource, String> {
        let (depth, moved) = unsafe { (of.depth.GetDesc(), of.motion.GetDesc()) };
        let [depth_as, stencil_as] = planes(depth.Format)
            .ok_or_else(|| format!("fgcar: depth format {} has no stencil", depth.Format.0))?;
        let motion_as = motion(moved.Format)
            .ok_or_else(|| format!("fgcar: unsupported motion format {}", moved.Format.0))?;
        let motion_size = if of.flags & LARGE_MOTION != 0 {
            [moved.Width as u32, moved.Height]
        } else {
            of.render
        };
        let holds = |d: &D3D12_RESOURCE_DESC, [width, height]: [u32; 2]| {
            d.Width >= width.into() && d.Height >= height
        };
        if !holds(&depth, of.render) || !holds(&moved, motion_size) {
            return Err(format!("fgcar: textures smaller than render {:?}", of.render));
        }

        self.frame = self.frame.wrapping_add(1);
        self.gone.retain(|(until, _)| *until != self.frame);
        if let Some(old) = self.textures.take_if(|t| t.size != of.render) {
            self.gone.push((self.frame.wrapping_add(FRAMES), old));
        }
        if self.textures.is_none() {
            self.textures = Some(Textures::new(device, of.render)?);
            (self.before, self.angle) = (false, None);
        }
        if of.reset {
            (self.before, self.angle) = (false, None);
        }

        let settings = Settings {
            render: of.render,
            motion_size,
            motion_scale: of.motion_scale,
            vehicle: VEHICLE,
            body: BODY,
            inverted: u32::from(of.flags & INVERTED != 0),
            before: u32::from(self.before),
            unit: unit(of.render),
            zone: 1.0 / of.render[0].max(of.render[1]) as f32,
            zoom: zoom(self.angle, of.angle),
        };
        (self.before, self.angle) = (true, sound(of.angle).then_some(of.angle));
        let t = self.textures.as_ref().ok_or("fgcar: no textures")?;
        let (now, last) = (
            &t.marks[(self.frame & 1) as usize],
            &t.marks[(self.frame & 1 ^ 1) as usize],
        );
        let at = self.frame % FRAMES * VIEWS * self.step;

        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr + at as usize;
            let place = |n: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: first + (n * self.step) as usize,
            };
            for (n, texture, format, plane) in [
                (0, of.depth, stencil_as, 1),
                (1, of.motion, motion_as, 0),
                (2, of.depth, depth_as, 0),
                (3, last, DXGI_FORMAT_R32_UINT, 0),
            ] {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            PlaneSlice: plane,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(texture, Some(&desc), place(n));
            }
            let written = [now, &t.field, &t.nearest, &t.edges];
            for (n, texture) in (4..).zip(written) {
                device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, place(n));
            }
            for tex in written {
                transition(list, tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            }
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.signature);
            list.SetComputeRoot32BitConstants(0, WORDS, (&raw const settings).cast(), 0);
            list.SetComputeRootDescriptorTable(
                1,
                D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: self.views.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(at),
                },
            );
            let tiles = of.render.map(|s| s.div_ceil(8));
            let run = |pass: usize, [x, y]: [u32; 2]| {
                list.SetPipelineState(&self.states[pass]);
                list.Dispatch(x, y, 1);
                uav_barrier(list);
            };
            run(NEAREST, tiles);
            run(MARK, tiles);
            for _ in 0..SPREADS {
                run(ROWS, [of.render[1], 1]);
                run(COLUMNS, [of.render[0], 1]);
            }
            for pass in [BOX, UNDER, FIELD] {
                run(pass, tiles);
            }
            for tex in written {
                transition(list, tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
            }
        }
        Ok(t.field.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_and_zoom_stay_within_bounds() {
        assert!(unit([1920, 1080]) < 0.49 / 1920.0 + 1e-6);
        assert!(unit([0, 0]) <= 0.49);
        assert_eq!(zoom(None, 1.0), 1.0);
        assert!((0.9..=1.1).contains(&zoom(Some(0.5), 2.5)));
    }
}
