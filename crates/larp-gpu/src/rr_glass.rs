use super::*;

pub(crate) const PREPASS: &str = "d2b169b82f67ec5b";
pub(crate) const SURFACE: (usize, u64) = (0, 936);
pub(super) const LAYER_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32_UINT;
const GLASS: usize = 0;

static SURFACES: Mutex<Option<(usize, u64)>> = Mutex::new(None);
static KEPT: Mutex<Option<Arc<Kept>>> = Mutex::new(None);
static PASSES: OnceLock<[Result<Pass, String>; 2]> = OnceLock::new();

pub(super) struct Kept {
    size: [u32; 2],
    pub(super) layer: ID3D12Resource,
    pub(super) hit: ID3D12Resource,
    frame: AtomicU64,
}

pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_RR_GLASS_GUIDES").ok().as_deref().is_none_or(|value| {
            !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        })
    })
}

pub(crate) fn note_surface(id: usize) {
    *SURFACES.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, crate::frame::current()));
}

pub(super) fn prewarm(device: &ID3D12Device) {
    PASSES.get_or_init(|| {
        [(KEEP, s!("keep_glass")), (GUIDES, s!("glass_guides"))].map(|(source, entry)| {
            compile_live_pass(device, &format!("{SHARED}{source}"), entry)
                .inspect_err(|error| tracing::warn!(%error, "RR glass guides: a pass was not made"))
        })
    });
}

fn pass(device: &ID3D12Device, which: usize) -> Result<&'static Pass, &'static str> {
    prewarm(device);
    PASSES.get().and_then(|passes| passes[which].as_ref().ok()).ok_or("a pass was not made")
}

fn kept(device: &ID3D12Device, size: [u32; 2]) -> Result<Arc<Kept>, &'static str> {
    let mut held = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(kept) = held.as_ref().filter(|kept| kept.size == size) {
        return Ok(kept.clone());
    }
    let made = Arc::new(Kept {
        size,
        layer: output_as(device, size, LAYER_FORMAT)?,
        hit: output_as(device, size, DXGI_FORMAT_R32_FLOAT)?,
        frame: AtomicU64::new(0),
    });
    *held = Some(made.clone());
    Ok(made)
}

fn say(step: &'static str, outcome: Result<(), &'static str>) {
    static TOLD: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
    let which = ["kept", "described", "remembered"].iter().position(|&known| known == step).unwrap_or(0);
    static MISSED: AtomicU64 = AtomicU64::new(0);
    match outcome {
        Ok(()) => {
            if !TOLD[which].swap(true, Relaxed) {
                tracing::info!(step, "RR glass guides: the glass is told to Ray Reconstruction as its own surface");
            }
        }
        Err(why) => {
            let frames = MISSED.fetch_add(1, Relaxed) + 1;
            if frames.is_power_of_two() {
                tracing::warn!(step, frames, why, "RR glass guides: a frame of glass was told as what lies behind it");
            }
        }
    }
}

pub(super) fn dispatch(list: &HostList, pass: &Pass, slot: &PrivateHeap, words: &[u32], size: [u32; 2], outputs: &[&ID3D12Resource]) {
    list.keep(&pass.root);
    list.keep(&pass.pso);
    let cmd = list.list();
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let change = |from, to| outputs.iter().map(|output| crate::host::transition(output, from, to)).collect::<Vec<_>>();
    // SAFETY: the held lease owns the descriptors and our outputs, which rest in READ between passes.
    unsafe {
        cmd.ResourceBarrier(&change(READ, uav));
        cmd.SetDescriptorHeaps(&[Some(slot.heap.clone())]);
        cmd.SetComputeRootSignature(&pass.root);
        cmd.SetPipelineState(&pass.pso);
        cmd.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        cmd.SetComputeRootDescriptorTable(1, slot.gpu);
        cmd.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
        cmd.ResourceBarrier(&change(uav, READ));
    }
}

pub(super) fn keep(
    list: &HostList,
    device: &ID3D12Device,
    pane: Option<usize>,
    size: [u32; 2],
    distance: &Surface,
    owners: &Surface,
    light: &pane_memory::Light,
) {
    if pane != Some(GLASS) || !(wanted() || pane_memory::wanted()) {
        return;
    }
    let kept = keep_surface(list, device, size, distance, owners);
    if let Ok(kept) = kept.as_ref()
        && pane_memory::wanted()
    {
        say("remembered", pane_memory::steady(list, device, size, light, kept));
    }
    say("kept", kept.map(drop));
}

fn keep_surface(
    list: &HostList,
    device: &ID3D12Device,
    size: [u32; 2],
    distance: &Surface,
    owners: &Surface,
) -> Result<Arc<Kept>, &'static str> {
    let noted = SURFACES.lock().unwrap_or_else(|e| e.into_inner()).take();
    let (id, _) = noted
        .filter(|&(_, frame)| frame == crate::frame::current())
        .ok_or("the glass's surface was not seen this frame")?;
    let [Some(layer)] = Surface::get_many([id]) else { return Err("the glass's surface is gone") };
    if !matches!(layer.desc().Format, DXGI_FORMAT_R32G32_UINT | DXGI_FORMAT_R32G32_TYPELESS) || !layer.usable(size, false) {
        return Err("the glass's surface has another shape");
    }
    let layout = plane_layout(list, &layer, 0, Some(barriers::LAYOUT_SHADER_RESOURCE)).ok_or("the glass's surface cannot be read here")?;
    let pass = pass(device, 0)?;
    let kept = kept(device, size)?;
    let mut lease = private_heap(device, Table::Reset).map_err(|_| "no descriptors")?;
    let extent = size.map(u64::from);
    let wide = |s: &Surface| [s.desc().Width, u64::from(s.desc().Height)];
    let slot = lease.get();
    slot.bind(device, 0, Some(layer.texture()), LAYER_FORMAT, wide(&layer), 0, false, Some(identity(&layer.host)));
    slot.bind(device, 1, Some(distance.texture()), DXGI_FORMAT_R32_FLOAT, wide(distance), 0, false, Some(identity(&distance.host)));
    slot.bind(device, 2, Some(owners.texture()), DXGI_FORMAT_R32_UINT, wide(owners), 0, false, Some(identity(&owners.host)));
    slot.bind(device, 3, Some(&kept.layer), LAYER_FORMAT, extent, 0, true, Some(identity(&kept)));
    slot.bind(device, 4, Some(&kept.hit), DXGI_FORMAT_R32_FLOAT, extent, 0, true, Some(identity(&kept)));
    let mut pairs = Brackets::default();
    pairs.add(&layer, 0, layout);
    layer.use_on(list, false);
    barriers::flush(list);
    list.mark_work();
    list.foreign(|| {
        pairs.emit(list, 0);
        dispatch(list, pass, lease.slot.as_ref().unwrap(), &size, size, &[&kept.layer, &kept.hit]);
        pairs.emit(list, 1);
    });
    kept.frame.store(crate::frame::current(), Relaxed);
    list.hold(Box::new((lease, kept.clone())));
    Ok(kept)
}

pub(super) fn describe(list: &HostList, size: [u32; 2], depth: &Surface, inverted: bool, camera: &[[[f32; 4]; 4]; 2], outputs: &Arc<Outputs>) {
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let fresh = kept.filter(|kept| kept.size == size && kept.frame.load(Relaxed) == crate::frame::current());
    if let Some(kept) = fresh.filter(|_| inverted && wanted()) {
        say("described", describe_surface(list, size, depth, camera, outputs, &kept));
    }
}

fn describe_surface(
    list: &HostList,
    size: [u32; 2],
    depth: &Surface,
    camera: &[[[f32; 4]; 4]; 2],
    outputs: &Arc<Outputs>,
    kept: &Arc<Kept>,
) -> Result<(), &'static str> {
    let device = &crate::host::host().ok_or("no device")?.device;
    let plane = depth_view_format(depth.desc().Format).ok_or("the depth has another format")?;
    let pass = pass(device, 1)?;
    let mut lease = private_heap(device, Table::Reset).map_err(|_| "no descriptors")?;
    let extent = size.map(u64::from);
    let half4 = DXGI_FORMAT_R16G16B16A16_FLOAT;
    let slot = lease.get();
    slot.bind(device, 0, Some(&kept.layer), LAYER_FORMAT, extent, 0, false, Some(identity(kept)));
    slot.bind(device, 1, Some(depth.texture()), plane, [depth.desc().Width, u64::from(depth.desc().Height)], 0, false, Some(identity(&depth.host)));
    slot.bind(device, 2, Some(&kept.hit), DXGI_FORMAT_R32_FLOAT, extent, 0, false, Some(identity(kept)));
    let written = [
        (&outputs.specular, half4),
        (&outputs.normal_roughness, half4),
        (&outputs.hit_distance, DXGI_FORMAT_R16_FLOAT),
        (&outputs.albedo, half4),
    ];
    for (i, (output, format)) in written.iter().enumerate() {
        slot.bind(device, 3 + i, Some(*output), *format, extent, 0, true, Some(identity(outputs)));
    }
    let mut words = [0u32; 16];
    words[..2].copy_from_slice(&size);
    words[4..].copy_from_slice(&camera_constants(camera));
    dispatch(list, pass, lease.slot.as_ref().unwrap(), &words, size, &written.map(|(output, _)| output));
    list.hold(Box::new((lease, kept.clone(), outputs.clone())));
    Ok(())
}

const SHARED: &str = r#"
bool glass_surface(uint2 word) {
    return (word.x & 0xffffffu) != 0u && asfloat(word.y) > 0.0;
}
"#;

const KEEP: &str = r#"
#define RS "RootConstants(num32BitConstants=2,b0), DescriptorTable(SRV(t0,numDescriptors=3), UAV(u0,numDescriptors=2))"
cbuffer Dimensions : register(b0) { uint2 size; };
Texture2D<uint2> layer_in : register(t0);
Texture2D<float> distance_in : register(t1);
Texture2D<uint> owners : register(t2);
RWTexture2D<uint2> layer_out : register(u0);
RWTexture2D<float> hit_out : register(u1);

[RootSignature(RS)]
[numthreads(8,8,1)]
void keep_glass(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    uint word = owners[id.xy];
    float distance = distance_in[id.xy];
    bool traced = word != 0xffffffffu && (word & 0xa0000000u) == 0x80000000u && isfinite(distance);
    layer_out[id.xy] = layer_in[id.xy];
    hit_out[id.xy] = traced ? distance : 0.0;
}
"#;

const GUIDES: &str = r#"
#define RS "RootConstants(num32BitConstants=16,b0), DescriptorTable(SRV(t0,numDescriptors=3), UAV(u0,numDescriptors=4))"
cbuffer Constants : register(b0) {
    uint2 size; uint2 unused;
    float3 right; float projection_x;
    float3 up; float projection_y;
    float3 forward; float unused_too;
};
Texture2D<uint2> layer_in : register(t0);
Texture2D<float> depth_in : register(t1);
Texture2D<float> pane_hit : register(t2);
RWTexture2D<float4> specular_out : register(u0);
RWTexture2D<float4> normals_out : register(u1);
RWTexture2D<float> hit_out : register(u2);
RWTexture2D<float4> albedo_out : register(u3);

float3 env_brdf(float3 f0, float alpha, float ndotv) {
    ndotv = abs(ndotv);
    float4 x = float4(1.0, ndotv, ndotv * ndotv, ndotv * ndotv * ndotv);
    float4 y = float4(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 m1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 m2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 m3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 m4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(m1, x.xy), y.xy) * rcp(dot(mul(m2, x.xyw), y.xyw));
    float scale = dot(mul(m3, x.xy), y.xy) * rcp(dot(mul(m4, x.xzw), y.xyw));
    bias *= saturate(f0.g * 50.0);
    return mad(f0, max(0.0, scale), max(0.0, bias));
}

float3 unpack_normal(uint word) {
    float2 enc = float2(word & 0xfffu, (word >> 12u) & 0xfffu) / 2047.5 - 1.0;
    float3 n = float3(enc, 1.0 - abs(enc.x) - abs(enc.y));
    float fold = saturate(-n.z);
    n.x -= n.x >= 0.0 ? fold : -fold;
    n.y -= n.y >= 0.0 ? fold : -fold;
    return normalize(n);
}

static const int2 NEIGHBOURS[24] = {
    int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
    int2(-1, -1), int2(1, -1), int2(-1, 1), int2(1, 1),
    int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2),
    int2(-2, -1), int2(-2, 1), int2(2, -1), int2(2, 1),
    int2(-1, -2), int2(1, -2), int2(-1, 2), int2(1, 2),
    int2(-2, -2), int2(2, -2), int2(-2, 2), int2(2, 2)
};

[RootSignature(RS)]
[numthreads(8,8,1)]
void glass_guides(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    uint2 layer = layer_in[id.xy];
    if (!glass_surface(layer) || asfloat(layer.y) < depth_in[id.xy] * 0.999) return;
    float3 n = unpack_normal(layer.x);
    float roughness = float((layer.x >> 24u) & 31u) / 31.0;
    float2 ndc = (float2(id.xy) + 0.5) / float2(size) * float2(2.0, -2.0) + float2(-1.0, 1.0);
    float3 ray = normalize(ndc.x / projection_x * right + ndc.y / projection_y * up + forward);
    float ndotv = saturate(dot(n, -ray));
    float distance = pane_hit[id.xy];
    [branch] if (distance == 0.0) {
        float best = 16.0;
        [loop] for (uint i = 0u; i < 24u; ++i) {
            if (i == 8u && distance != 0.0) break;
            int2 at = int2(id.xy) + NEIGHBOURS[i];
            if (any(at < 0) || any(at >= int2(size))) continue;
            float tap = pane_hit[at];
            uint2 other = layer_in[at];
            if (tap == 0.0 || !glass_surface(other)) continue;
            float gap = dot(float2(NEIGHBOURS[i]), float2(NEIGHBOURS[i]));
            if (gap < best && dot(n, unpack_normal(other.x)) > 0.95) {
                distance = tap;
                best = gap;
            }
        }
    }
    float3 specular = env_brdf(0.04, roughness * roughness, ndotv);
    specular_out[id.xy] = float4(specular, 1.0);
    normals_out[id.xy] = float4(n, roughness);
    hit_out[id.xy] = distance < 0.0 ? 65504.0 : min(distance, 65504.0);
    float fresnel = saturate(max(specular.r, max(specular.g, specular.b)));
    float kept = saturate(1.0 - saturate(fresnel * 2.5 + 0.35 * (1.0 - roughness)));
    float4 albedo = albedo_out[id.xy];
    albedo_out[id.xy] = float4(albedo.rgb * kept, albedo.a);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrdecode::tests::f16_to_f32;

    const WIDE: usize = 5;
    const SIZE: [u32; 2] = [WIDE as u32, 1];
    const PITCH: usize = 256;
    const PLANE: usize = 512;
    const BEFORE: [[u16; 4]; 4] = [
        [0x3400, 0x3500, 0x3600, 0x3700],
        [0x3800, 0x3900, 0x3a00, 0x3b00],
        [0x4900, 0, 0, 0],
        [0x3800, 0x3400, 0x3a00, 0x3c00],
    ];

    fn env_brdf(f0: f32, alpha: f32, ndotv: f32) -> f32 {
        let x = [1.0, ndotv, ndotv * ndotv, ndotv * ndotv * ndotv];
        let y = [1.0, alpha, alpha * alpha, alpha * alpha * alpha];
        let dot = |rows: &[&[f32]], x: &[f32], y: &[f32]| {
            rows.iter().zip(y).map(|(row, y)| row.iter().zip(x).map(|(m, x)| m * x).sum::<f32>() * y).sum::<f32>()
        };
        let bias = dot(&[&[0.99044, -1.28514], &[1.29678, -0.755907]], &x[..2], &y[..2])
            / dot(
                &[&[1.0, 2.92338, 59.4188], &[20.3225, -27.0302, 222.592], &[121.563, 626.13, 316.627]],
                &[x[0], x[1], x[3]],
                &[y[0], y[1], y[3]],
            );
        let scale = dot(&[&[0.0365463, 3.32707], &[9.0632, -9.04756]], &x[..2], &y[..2])
            / dot(
                &[&[1.0, 3.59685, -1.36772], &[9.04401, -16.3174, 9.22949], &[5.56589, 19.7886, -20.2123]],
                &[x[0], x[2], x[3]],
                &[y[0], y[1], y[3]],
            );
        f0 * scale.max(0.0) + (bias * (f0 * 50.0).min(1.0)).max(0.0)
    }

    fn glass_word(normal: [u32; 2], roughness: u32) -> u32 {
        normal[0] | (normal[1] << 12) | (roughness << 24)
    }

    fn guides_on_the_card(layer: [[u32; 2]; WIDE], distance: [f32; WIDE], owners: [u32; WIDE], depth: [f32; WIDE]) -> [[[u16; 4]; WIDE]; 4] {
        let half4 = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let float = DXGI_FORMAT_R32_FLOAT;
        let written = [half4, half4, DXGI_FORMAT_R16_FLOAT, half4];
        unsafe {
            let device = crate::host::test_device();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let buffer = |heap, state| {
                let mut out: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: (8 * PLANE) as u64,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap();
                out.unwrap()
            };
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let read = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let texture_at = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let buffer_at = |buffer: &ID3D12Resource, plane: usize, format| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: (plane * PLANE) as u64,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: SIZE[0],
                            Height: SIZE[1],
                            Depth: 1,
                            RowPitch: PITCH as u32,
                        },
                    },
                },
            };
            let mut mapped = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut mapped)).unwrap();
            let filled = |plane: usize, format, bytes: &[u8]| {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>().add(plane * PLANE), bytes.len());
                let texture = output_as(&device, SIZE, format).unwrap();
                let copied = D3D12_RESOURCE_STATE_COPY_DEST;
                list.ResourceBarrier(&[crate::host::transition(&texture, READ, copied)]);
                list.CopyTextureRegion(&texture_at(&texture), 0, 0, 0, &buffer_at(&upload, plane, format), None);
                list.ResourceBarrier(&[crate::host::transition(&texture, copied, READ)]);
                texture
            };
            let bytes = |words: &[u32]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>();
            let layer_in = filled(0, LAYER_FORMAT, &bytes(layer.as_flattened()));
            let distance_in = filled(1, float, &bytes(&distance.map(f32::to_bits)));
            let owners_in = filled(2, DXGI_FORMAT_R32_UINT, &bytes(&owners));
            let depth_in = filled(3, float, &bytes(&depth.map(f32::to_bits)));
            let guides: [ID3D12Resource; 4] = std::array::from_fn(|i| {
                let channels = if written[i] == half4 { 4 } else { 1 };
                let pixel: Vec<u8> = BEFORE[i][..channels].iter().flat_map(|half| half.to_le_bytes()).collect();
                filled(4 + i, written[i], &pixel.repeat(WIDE))
            });
            let kept_layer = output_as(&device, SIZE, LAYER_FORMAT).unwrap();
            let kept_hit = output_as(&device, SIZE, float).unwrap();
            let run = |which: usize, views: &[(&ID3D12Resource, DXGI_FORMAT)], words: &[u32]| {
                let pass = pass(&device, which).unwrap();
                let mut lease = private_heap(&device, Table::Reset).unwrap();
                let slot = lease.get();
                for (i, (texture, format)) in views.iter().enumerate() {
                    slot.bind(&device, i, Some(*texture), *format, SIZE.map(u64::from), 0, i >= 3, None);
                }
                let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                let change = |from, to| views[3..].iter().map(|(texture, _)| crate::host::transition(texture, from, to)).collect::<Vec<_>>();
                list.ResourceBarrier(&change(READ, uav));
                list.SetDescriptorHeaps(&[Some(slot.heap.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, slot.gpu);
                list.Dispatch(SIZE[0].div_ceil(GROUP), SIZE[1].div_ceil(GROUP), 1);
                list.ResourceBarrier(&change(uav, READ));
                lease
            };
            let keeping = run(
                0,
                &[(&layer_in, LAYER_FORMAT), (&distance_in, float), (&owners_in, DXGI_FORMAT_R32_UINT), (&kept_layer, LAYER_FORMAT), (&kept_hit, float)],
                &SIZE,
            );
            let mut words = [0u32; 16];
            words[..2].copy_from_slice(&SIZE);
            words[4..].copy_from_slice(&[1.0, 0.0, 0.0, 1e6, 0.0, 1.0, 0.0, 1e6, 0.0, 0.0, -1.0, 0.0].map(f32::to_bits));
            let mut views = vec![(&kept_layer, LAYER_FORMAT), (&depth_in, float), (&kept_hit, float)];
            views.extend(guides.iter().zip(written));
            let describing = run(1, &views, &words);
            for (i, (guide, format)) in guides.iter().zip(written).enumerate() {
                let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
                list.ResourceBarrier(&[crate::host::transition(guide, READ, source)]);
                list.CopyTextureRegion(&buffer_at(&read, i, format), 0, 0, 0, &texture_at(guide), None);
            }
            upload.Unmap(0, None);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while fence.GetCompletedValue() == 0 {
                assert!(std::time::Instant::now() < end);
                std::thread::yield_now();
            }
            device.GetDeviceRemovedReason().unwrap();
            drop((keeping, describing));
            read.Map(0, None, Some(&mut mapped)).unwrap();
            let got = std::array::from_fn(|i| {
                let channels = if written[i] == half4 { 4 } else { 1 };
                std::array::from_fn(|x| {
                    let pixel = mapped.cast::<u8>().add(i * PLANE).cast::<u16>().add(x * channels);
                    std::array::from_fn(|k| if k < channels { pixel.add(k).read() } else { 0 })
                })
            });
            read.Unmap(0, None);
            got
        }
    }

    #[test]
    fn glass_in_front_is_told_as_its_own_surface_and_the_rest_is_left_alone_on_d3d12() {
        const TILTED: [u32; 2] = [3071, 2048];
        const SIDEWAYS: [u32; 2] = [4095, 2048];
        const ROUGHNESS: u32 = 8;
        const TRACED: u32 = 0x8000_0000;
        const NO_RAY: u32 = u32::MAX;
        let (near, far) = (0.5f32.to_bits(), 0.25f32.to_bits());
        let tilted = [glass_word(TILTED, ROUGHNESS), near];
        let layer = [
            tilted,
            [glass_word(SIDEWAYS, ROUGHNESS), near],
            tilted,
            [0, near],
            [glass_word(TILTED, ROUGHNESS), far],
        ];
        let [specular, normals, hit, albedo] = guides_on_the_card(
            layer,
            [7.0, 3.0, 99.0, 5.0, 5.0],
            [TRACED, TRACED, NO_RAY, TRACED, TRACED],
            [0.25, 0.25, 0.25, 0.25, 0.5],
        );

        let encoded = TILTED.map(|v| v as f32 / 2047.5 - 1.0);
        let normal = [encoded[0], encoded[1], 1.0 - encoded[0].abs() - encoded[1].abs()];
        let length = normal.iter().map(|v| v * v).sum::<f32>().sqrt();
        let normal = normal.map(|v| v / length);
        let roughness = ROUGHNESS as f32 / 31.0;
        let reflected = env_brdf(0.04, roughness * roughness, normal[2]);
        let diffuse = 1.0 - (reflected * 2.5 + 0.35 * (1.0 - roughness)).clamp(0.0, 1.0);
        let close = |got: [u16; 4], want: [f32; 4], what: &str| {
            let got = got.map(f16_to_f32);
            assert!(got.iter().zip(want).all(|(got, want)| (got - want).abs() < 2e-3), "{what}: {got:?}, expected {want:?}");
        };
        for x in [0, 2] {
            close(specular[x], [reflected, reflected, reflected, 1.0], "specular albedo");
            close(normals[x], [normal[0], normal[1], normal[2], roughness], "normal and roughness");
            let before = BEFORE[3].map(f16_to_f32);
            close(albedo[x], [before[0] * diffuse, before[1] * diffuse, before[2] * diffuse, before[3]], "diffuse albedo");
        }
        assert_eq!(f16_to_f32(hit[0][0]), 7.0, "the pane's own ray");
        assert_eq!(f16_to_f32(hit[2][0]), 7.0, "the nearest ray of a pane facing the same way");
        for x in [3, 4] {
            assert_eq!([specular[x], normals[x], hit[x], albedo[x]], BEFORE, "pixel {x}");
        }
    }
}
