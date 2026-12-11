//! Host pipelines for title pipelines (decision 0007, step 3): the
//! title's graphics state with the translated shaders, under a root
//! signature of our own that the translated shaders' bindings define
//! (`larp_shader::emit`): per stage one block of root constants for the
//! user data, root views for the title's root views, static samplers for
//! the immediate samplers, and directly indexed heaps.

use std::ffi::{CStr, CString};
use std::sync::{Arc, OnceLock};

use larp_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::{Shader, Translated};
use crate::host::host;

#[cfg(test)]
#[path = "host/tests.rs"]
mod tests;

/// A stream's graphics state, owned (the title's stream lives only for the
/// creation call). Subobjects the stream leaves out keep D3D12's defaults.
pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    /// Input elements, their names pointing into `names`.
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    samples: DXGI_SAMPLE_DESC,
}

// SAFETY: `inputs`'s `SemanticName` pointers reference the `CString` heap buffers owned by
// `names`; after construction the state is only read.
unsafe impl Send for GraphicsState {}
// SAFETY: as above.
unsafe impl Sync for GraphicsState {}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        }
    }
}

/// Integer render target formats: D3D12 cannot blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The title's blend state as the host takes it: blending off on integer
/// render targets. The console ignores blending there, and titles leave it
/// on (the world sets it on an `R8_UINT` target), but D3D12 does not allow
/// it: vkd3d-proton refuses such a pipeline with `E_INVALIDARG` ("using
/// integer format is not supported"), and its draws are lost. With one
/// description for every target, each target gets its own copy so the
/// others keep theirs.
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |i: usize| {
        blend.RenderTarget[if per_target { i } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..count).any(|i| integer_format(targets.RTFormats[i]) && blends(i)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for i in 0..count {
        if integer_format(targets.RTFormats[i]) {
            host.RenderTarget[i].BlendEnable = false.into();
        }
    }
    host
}

impl GraphicsState {
    /// Takes in one subobject of a stream: its type, then its data at +4
    /// (+8 for those holding pointers). Whether it took anything from it.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`.
    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) -> bool {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned(),
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return false;
                    }
                    let elements = std::slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|e| CStr::from_ptr(e.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs = elements
                        .iter()
                        .zip(&self.names)
                        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(name.as_ptr().cast()),
                            Format: DXGI_FORMAT(
                                crate::resource::pc_format(e.Format.0 as u32) as i32
                            ),
                            ..*e
                        })
                        .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(data.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(data.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for f in &mut self.targets.RTFormats {
                        f.0 = crate::resource::target_format(crate::resource::pc_format(
                            f.0 as u32,
                        )) as i32;
                    }
                }
                16 => {
                    let f = data.cast::<u32>().read_unaligned();
                    self.depth_format = DXGI_FORMAT(crate::resource::pc_format(f) as i32);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => return false,
            }
        }
        true
    }

    /// Installs input layout elements directly from owned semantic names and
    /// `[semantic_index, format, input_slot, aligned_byte_offset, input_slot_class, instance_data_step_rate]`
    /// records (matching `read(12, ...)` without an intermediate copy).
    pub(crate) fn set_input_layout(
        &mut self,
        names: Vec<CString>,
        fields: impl IntoIterator<Item = [u32; 6]>,
    ) {
        self.names = names;
        self.inputs = self
            .names
            .iter()
            .zip(fields)
            .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: f[0],
                Format: DXGI_FORMAT(crate::resource::pc_format(f[1]) as i32),
                InputSlot: f[2],
                AlignedByteOffset: f[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
                InstanceDataStepRate: f[5],
            })
            .collect();
    }

    /// Everything the state holds, as text: part of a pipeline's name in
    /// its blob on disk and of the key a title pipeline has across runs.
    pub(crate) fn describe(&self) -> String {
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if self.depth_bounds {
            " depth-bounds"
        } else {
            ""
        };
        format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            self.blend,
            self.sample_mask,
            self.rasterizer,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            self.depth_format.0,
            self.samples
        )
    }

    fn depth1(&self) -> D3D12_DEPTH_STENCIL_DESC1 {
        let d = &self.depth;
        D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: d.DepthEnable,
            DepthWriteMask: d.DepthWriteMask,
            DepthFunc: d.DepthFunc,
            StencilEnable: d.StencilEnable,
            StencilReadMask: d.StencilReadMask,
            StencilWriteMask: d.StencilWriteMask,
            FrontFace: d.FrontFace,
            BackFace: d.BackFace,
            DepthBoundsTestEnable: self.depth_bounds.into(),
        }
    }

    /// The vertex buffer slots the input layout reads.
    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    /// The input elements with their byte offsets worked out.
    fn elements(&self) -> Vec<Input> {
        let mut next = [0u32; 32];
        self.inputs
            .iter()
            .map(|e| {
                let slot = e.InputSlot.min(31) as usize;
                let format = e.Format.0 as u32;
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                } else {
                    e.AlignedByteOffset
                };
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                // Saturating: a catalog record can name an offset near
                // u32::MAX, which wrapped (or panicked in debug) here.
                next[slot] = offset.saturating_add(bytes);
                Input {
                    slot: slot as u32,
                    offset,
                    format,
                    per_instance: e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

/// One input element: vertex buffer slot, byte offset, format.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

/// The console's own primitive topology types.
const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

/// One stage of a host pipeline and where its bindings go.
pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    /// The root parameter of its user data, and its size in dwords.
    pub(crate) user_data: Option<(u32, u32)>,
    /// Root parameters of its root views: (title root parameter, ours).
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    /// Root UAVs: one-view tables.
    pub(crate) root_uavs: Vec<(u8, u32)>,
    /// Superset root signature only: immediate-sampler table `(root_param, list_id)`.
    pub(crate) sampler_table: Option<(u32, super::superset::SamplerListId)>,
    /// The program walks structures by the sites table
    /// (`larp_shader::emit::sites::listed`) and binds no host structure
    /// view: what `crate::rt::walks_bound` is told of at each bind.
    pub(crate) walks_listed: bool,
    /// Its replacement picks structures from the view heap
    /// (`crate::shader_replace::heap_structures`): each bind keeps what the
    /// heap's structure slots show (`crate::rt::heap_structures`).
    pub(crate) heap_structures: bool,
    /// The stage runs its program's quad mask variant (`Shader::quad_translated`).
    pub(crate) quad: bool,
    /// The stage fell back to the unreplaced translation after D3D12 refused
    /// a pipeline that used a shader replacement (`Shader::unreplaced_translated`).
    pub(crate) fallback: bool,
    /// What a bind reads of the stage's program ([`Plan`]).
    pub(crate) plan: Arc<Plan>,
}

/// What a bind of a stage reads of its program alone, laid out once when
/// the host pipeline is made (`crate::draw`'s `bind` and `table_lists`).
pub(crate) struct Plan {
    /// It reads its view tables through lists (`t<SLOT_TABLES>`).
    pub(crate) lists: bool,
    /// It unpacks raw-view alignment shifts from bits 29..=30 of `SLOT_TABLES`
    /// words.
    pub(crate) packed_shifts: bool,
    /// It reads title memory by address (`t<SLOT_MEMORY>`); it traces a
    /// host structure (a structure view's root SRV).
    pub(crate) memory: bool,
    pub(crate) structures: bool,
    /// The root SRV slots whose raw view's early bytes the shader adds
    /// (`USER_VIEW_BIAS`), one bit per slot.
    pub(crate) biased: [u64; 4],
    /// The user-data entry that holds structure view k's title address:
    /// (root parameter, dword).
    pub(crate) structure_user: [Option<(u8, u32)>; larp_shader::emit::sites::RTAS_VIEWS as usize],
    /// The used-resource entries read through tables.
    pub(crate) table_used: Vec<larp_shader::UsedResource>,
    /// The tables whose user-data dword the stage reads or whose entries it
    /// names, by root parameter in order.
    pub(crate) tables: Vec<TablePlan>,
}

/// One table of a [`Plan`].
pub(crate) struct TablePlan {
    pub(crate) slot: u8,
    /// Its used-resource entries.
    pub(crate) used: Vec<larp_shader::UsedResource>,
    /// The kind the stage names entry k as (its first used-resource entry
    /// there), for k up to the highest entry it names.
    pub(crate) named: Vec<Option<larp_shader::ResourceType>>,
    /// The entries it names, a bit each (entry k: bit k % 64 of word
    /// k / 64): what a bind tests a list's owed entries against.
    pub(crate) named_bits: Vec<u64>,
    /// The views it picks by a root constant (`root_indexed_views`).
    pub(crate) indexed: Vec<larp_shader::resource::RootIndexedView>,
    /// The entries the shader moves halves through (`half_views`), in order,
    /// each once; and their dwords as the shader gives them.
    pub(crate) halves: Vec<u32>,
    pub(crate) half_dwords: Vec<u32>,
    /// The entries whose dword the shader takes as a view's slot alone
    /// (`slot_views`), as bits (entry k is bit k % 64 of word k / 64);
    /// `every_slot`: every entry of the table. At the others a buffer
    /// view's bytes may be named by their place.
    pub(crate) slot_bits: Vec<u64>,
    pub(crate) every_slot: bool,
    /// The constant views in the table the shader reads (`constant_reads`):
    /// dword of the view, end of its reads at fixed offsets, reads at
    /// computed ones. Diagnostics builds.
    #[cfg(feature = "diagnostics")]
    pub(crate) constant_reads: Vec<(u32, u32, u32)>,
}

impl Plan {
    pub(super) fn of(t: &Translated) -> Plan {
        use larp_shader::RootType;
        use larp_shader::emit::{SLOT_MEMORY, SLOT_TABLES, USER_VIEW_BIAS, sites};
        let host = &t.host;
        let mut biased = [0u64; 4];
        for u in host.user_data.iter().filter(|u| u.root == RootType::Other(USER_VIEW_BIAS)) {
            biased[usize::from(u.slot / 64)] |= 1 << (u.slot % 64);
        }
        let mut structure_user = [None; sites::RTAS_VIEWS as usize];
        for (k, user) in structure_user.iter_mut().enumerate() {
            *user = host
                .user_data
                .iter()
                .find(|u| u.root == RootType::Other(sites::USER_RTAS + k as u32))
                .map(|u| (u.slot, u.dword));
        }
        let table_used: Vec<_> = t.used.iter().filter(|u| u.root == RootType::Table).copied().collect();
        let mut slots: Vec<u8> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .chain(table_used.iter().map(|u| u.slot))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let tables = slots
            .into_iter()
            .map(|slot| {
                let used: Vec<_> = table_used.iter().filter(|u| u.slot == slot).copied().collect();
                let mut named = Vec::new();
                for u in &used {
                    let k = (u.table_offset_dwords / 8) as usize;
                    if named.len() <= k {
                        named.resize(k + 1, None);
                    }
                    named[k].get_or_insert(u.kind);
                }
                let mut named_bits = vec![0u64; named.len().div_ceil(64)];
                for (k, _) in named.iter().enumerate().filter(|(_, kind)| kind.is_some()) {
                    named_bits[k / 64] |= 1 << (k % 64);
                }
                let half_dwords: Vec<u32> = host.half_views.iter().filter(|h| h.0 == slot).map(|h| h.1).collect();
                let mut halves: Vec<u32> = half_dwords.iter().map(|d| d / 8).collect();
                halves.sort_unstable();
                halves.dedup();
                TablePlan {
                    slot,
                    used,
                    named,
                    named_bits,
                    indexed: host.root_indexed_views.iter().filter(|v| v.table_slot == slot).copied().collect(),
                    halves,
                    half_dwords,
                    slot_bits: {
                        let mut bits = Vec::new();
                        for v in host.slot_views.iter().filter(|v| v.0 == slot && v.1 != larp_shader::emit::EVERY_ENTRY) {
                            let at = v.1 as usize / 64;
                            if bits.len() <= at {
                                bits.resize(at + 1, 0u64);
                            }
                            bits[at] |= 1 << (v.1 % 64);
                        }
                        bits
                    },
                    every_slot: host.slot_views.contains(&(slot, larp_shader::emit::EVERY_ENTRY)),
                    #[cfg(feature = "diagnostics")]
                    constant_reads: host
                        .constant_reads
                        .iter()
                        .filter(|r| r.0 == slot)
                        .map(|&(_, dword, end, computed)| (dword, end, computed))
                        .collect(),
                }
            })
            .collect();
        Plan {
            lists: host.root_srvs.contains(&SLOT_TABLES),
            packed_shifts: host.packed_shifts,
            memory: host.root_srvs.contains(&SLOT_MEMORY),
            structures: host.root_srvs.iter().any(|&s| sites::is_rtas_slot(s)),
            biased,
            structure_user,
            table_used,
            tables,
        }
    }

    /// Whether the shader adds the early bytes of root SRV `slot`'s raw view.
    pub(crate) fn biased(&self, slot: u8) -> bool {
        self.biased[usize::from(slot / 64)] & 1 << (slot % 64) != 0
    }
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        if self.quad {
            self.shader.quad_translated()
        } else if self.fallback {
            self.shader.unreplaced_translated()
        } else {
            self.shader.translated()
        }
        .expect("host pipelines are made from translated shaders")
    }
}

pub(crate) struct HostPipeline {
    /// A compute pipeline (else graphics).
    pub(crate) compute: bool,
    /// A mesh pipeline (graphics without vertex input).
    pub(crate) mesh: bool,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    /// 128-bit content hash of the serialized D3D12 root signature blob (for `LARP_DRAW_STATE_STATS=1`).
    pub(crate) root_blob_hash: [u64; 2],
    /// Built against a shared canonical superset root signature (`LARP_SUPERSET_ROOT_SIG=1`).
    pub(crate) uses_superset_root: bool,
    /// Vertex, then pixel stage, or the compute stage.
    pub(crate) stages: Vec<Stage>,
    /// The vertex buffer slots it reads (bit per slot).
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    /// Has the geometry stage that completes the console's rectangles
    /// (`larp_shader::emit::rect_list_gs`): its rectangle draws go out
    /// as the title gives them, three vertices a rectangle.
    pub(crate) rects: bool,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: String,
    /// Bitmask of `LARP_TIME_HASH` targets present in this pipeline.
    pub(crate) timed_shaders: u16,
    /// Pre-interned `LARP_TIME_TOP` shader ids for this pipeline (`&[]` when OFF).
    pub(crate) top_shaders: &'static [u32],
    /// Pre-interned `LARP_TIME_TOP` ids for indirect `ExecuteIndirect` compute dispatches (`&[]` when OFF or non-compute).
    pub(crate) indirect_top_shaders: &'static [u32],
    /// Its depth, stencil, cull and blend state in short, for the frame
    /// listing (empty for compute).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) state: String,
    /// The title's sample count and sample mask for it (1 and all enabled for
    /// compute): what the quad sample mask is compared with
    /// (`crate::draw::State::quad_class`).
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// A quad mask variant (`super::quad_pipeline`) of a title pipeline with
    /// no pixel stage, which it was given (`super::quad_mask_stage`).
    pub(crate) quad_stage: bool,
    /// What the card's time spent in it goes under (`crate::cardzones::pipeline`): made at its
    /// first mark and kept for the run.
    pub(crate) card_name: std::sync::OnceLock<&'static str>,
}

thread_local! {
    static REFUSAL: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

fn note_refusal(error: &windows::core::Error) {
    REFUSAL.set(Some(error.code().0));
}

pub(super) fn take_refusal() -> Option<i32> {
    REFUSAL.take()
}

/// How [`with_rect_fallback`] ended.
#[derive(Debug)]
enum Fallback<T> {
    /// Made, with the rectangle geometry stage if the `bool`.
    Made(T, bool),
    /// Its blob is on disk: not made now (`super::blobs::unless_on_disk`),
    /// and not refused.
    PassedOver,
    /// The host refused it.
    Refused(windows::core::Error),
}

/// A graphics pipeline by `make(with_gs)`: with the rectangle geometry
/// stage if `gs`, once more without it (after `retrying`) if the host
/// refused that. A creation `passed_over` says was passed over, the first
/// or the one without the geometry stage, is neither tried again nor
/// refused.
fn with_rect_fallback<T>(
    gs: bool,
    mut make: impl FnMut(bool) -> windows::core::Result<T>,
    passed_over: impl Fn() -> bool,
    retrying: impl FnOnce(),
) -> Fallback<T> {
    let made = make(gs);
    if made.is_err() && passed_over() {
        return Fallback::PassedOver;
    }
    let (made, gs) = match made {
        Err(_) if gs => {
            retrying();
            (make(false), false)
        }
        made => (made, gs),
    };
    match made {
        Ok(pso) => Fallback::Made(pso, gs),
        Err(_) if passed_over() => Fallback::PassedOver,
        Err(e) => Fallback::Refused(e),
    }
}

/// Logs a pipeline that gets no host pipeline, once per reason.
fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "host pipeline: none for this pipeline, {reason}");
    }
    None
}

/// Runtime env var for read-only root descriptor / table promotion (`off`|`1`/`safe`|`all`).
pub(crate) const ROOT_DATA_STATIC_ENV: &str = "LARP_ROOT_DATA_STATIC";
/// second-bank PSO / `LARP_OPT_ACTIVE(_B)` toggle name for safe read-only root promotion.
pub(crate) const ROOT_DATA_STATIC_OPT: &str = "W9-ROOT-DATA-STATIC";
/// second-bank PSO / `LARP_OPT_ACTIVE(_B)` toggle name for safe + title-SRV read-only root promotion.
pub(crate) const ROOT_DATA_STATIC_ALL_OPT: &str = "W9-ROOT-DATA-STATIC-ALL";

/// Root descriptor / descriptor-table data volatility mode (`LARP_ROOT_DATA_STATIC` / `W9-ROOT-DATA-STATIC`).
///
/// Safety proof for promoted root parameters (`DATA_STATIC_WHILE_SET_AT_EXECUTE`):
/// - Title Root CBVs (`D3D12_ROOT_PARAMETER_TYPE_CBV`, `b*` in `ROOT_CBV_SPACE`): backed by
///   per-list upload blocks (`upload_view`), `list.scratch` (`defer_fill` runs on CPU before
///   `ExecuteCommandLists`), `card_constants`, `zeros`, or 256B-aligned CBV shadows. Shaders
///   cannot write CBVs, so promoting CBVs from `DATA_VOLATILE` to `DATA_STATIC_WHILE_SET_AT_EXECUTE`
///   is sound and allows Blackwell `nvwgf2umx` to promote uniform constant loads to 1-cycle `ULDC`.
/// - `SLOT_TABLES` (`t252`, 1-view SRV descriptor table): backed by the command list scratch chunk
///   populated exclusively by the CPU before `ExecuteCommandLists`; zero GPU writes. The dynamic
///   heap descriptor slot is written prior to execute and held alive until GPU completion.
///   Uses `DESCRIPTORS_VOLATILE | DATA_STATIC_WHILE_SET_AT_EXECUTE` (legal in Root Signature 1.1).
/// - `SLOT_SHIFTS` (`t253`, root SRV) and `SLOT_STRIDES` (`t255`, root SRV): backed by
///   `HostHeap::{shifts,strides}` CPU-written upload/card-mapped tables; zero GPU writes; slots
///   referenced by in-flight draws are never recycled before GPU completion.
/// - `AllReadOnly` (opt-in `LARP_ROOT_DATA_STATIC=all` / `W9-ROOT-DATA-STATIC-ALL=1`): also
///   promotes title root SRVs (`slot < SLOT_RTAS`) to `DATA_STATIC_WHILE_SET_AT_EXECUTE`.
///
/// Strictly kept `DATA_VOLATILE` in ALL modes (zero exceptions):
/// - ALL root UAVs (`&t.root_uavs`: tabled title UAVs and direct root UAVs `SLOT_FAULTS`,
///   `SLOT_RT_COUNTS`, `rt::is_positions_slot`): shader-written during execute.
/// - `SLOT_MEMORY` (`t254`, root SRV): title-memory page directory / writable-alias boundary.
/// - `SLOT_RTAS` (`t248..t251`, `is_rtas_slot` root SRVs): raytracing TLAS structures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum RootDataStatic {
    /// Default OFF: 100% `DATA_VOLATILE` (bit-exact baseline root signature & blob cache).
    #[default]
    Off,
    /// Strictly read-only promotion: Root CBVs + `SLOT_TABLES` (`t252`) + `SLOT_SHIFTS` (`t253`) +
    /// `SLOT_STRIDES` (`t255`).
    Safe,
    /// `Safe` + title Root SRVs (`slot < SLOT_RTAS`), still keeping ALL UAVs, `SLOT_MEMORY` (`t254`),
    /// and `SLOT_RTAS` (`t248..t251`) strictly `DATA_VOLATILE`.
    AllReadOnly,
}

pub(crate) fn parse_root_data_static(
    env_val: Option<&str>,
    opt_safe: bool,
    opt_all: bool,
) -> RootDataStatic {
    if let Some(raw) = env_val {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.eq_ignore_ascii_case("all")
                || trimmed.eq_ignore_ascii_case("full")
                || trimmed == "2"
            {
                return RootDataStatic::AllReadOnly;
            }
            if trimmed == "1"
                || trimmed.eq_ignore_ascii_case("safe")
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("on")
            {
                return RootDataStatic::Safe;
            }
            if trimmed == "0"
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("false")
            {
                return RootDataStatic::Off;
            }
            tracing::warn!(
                value = %trimmed,
                "{ROOT_DATA_STATIC_ENV}: unknown value (expected off|1|safe|all); leaving off"
            );
            return RootDataStatic::Off;
        }
    }
    if opt_all {
        RootDataStatic::AllReadOnly
    } else if opt_safe {
        RootDataStatic::Safe
    } else {
        RootDataStatic::Off
    }
}

pub(crate) fn root_data_static_bank0() -> RootDataStatic {
    static MODE: std::sync::OnceLock<RootDataStatic> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let opt_safe = larp_core::opts::enabled(ROOT_DATA_STATIC_OPT, false);
        let opt_all = larp_core::opts::enabled(ROOT_DATA_STATIC_ALL_OPT, false);
        let env_val = std::env::var(ROOT_DATA_STATIC_ENV).ok();
        let mode = parse_root_data_static(env_val.as_deref(), opt_safe, opt_all);
        if mode != RootDataStatic::Off {
            tracing::info!(
                ?mode,
                "root descriptors: DATA_STATIC_WHILE_SET_AT_EXECUTE active on bank 0 (all UAVs, SLOT_MEMORY t254, and SLOT_RTAS remain DATA_VOLATILE)"
            );
        }
        mode
    })
}

#[inline]
pub(crate) fn descriptor_range_flags(
    uav: bool,
    slot: u8,
    mode: RootDataStatic,
) -> D3D12_DESCRIPTOR_RANGE_FLAGS {
    if !uav && mode != RootDataStatic::Off && slot == larp_shader::emit::SLOT_TABLES {
        D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
    } else {
        D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
    }
}

#[inline]
pub(crate) fn root_descriptor_flags(
    kind: D3D12_ROOT_PARAMETER_TYPE,
    slot: u8,
    mode: RootDataStatic,
) -> D3D12_ROOT_DESCRIPTOR_FLAGS {
    if mode == RootDataStatic::Off || kind == D3D12_ROOT_PARAMETER_TYPE_UAV {
        return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE;
    }
    if kind == D3D12_ROOT_PARAMETER_TYPE_CBV {
        return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
    }
    if kind == D3D12_ROOT_PARAMETER_TYPE_SRV {
        if slot == larp_shader::emit::SLOT_MEMORY || larp_shader::emit::sites::is_rtas_slot(slot) {
            return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE;
        }
        if slot == larp_shader::emit::SLOT_SHIFTS || slot == larp_shader::emit::SLOT_STRIDES {
            return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
        }
        if mode == RootDataStatic::AllReadOnly {
            return D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
        }
    }
    D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
}

impl HostPipeline {
    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader. With `quad`, the quad mask
    /// variant of the graphics one (`super::quad_pipeline`).
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool) -> Option<HostPipeline> {
        Self::new_with_policy(
            shaders,
            g,
            quad,
            root_data_static_bank0(),
            super::superset::superset_root_sig_bank0(),
        )
    }

    pub(crate) fn new_with_policy(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        root_mode: RootDataStatic,
        superset_root_sig: bool,
    ) -> Option<HostPipeline> {
        Self::build(shaders, g, quad, root_mode, superset_root_sig, false)
    }

    fn build(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        root_mode: RootDataStatic,
        superset_root_sig: bool,
        fallback: bool,
    ) -> Option<HostPipeline> {
        let _zone = larp_tracy::zone!("host pipeline", "{shaders:?}");
        // For the report when the host device is removed: what this thread
        // has on disk from here on.
        super::blobs::label(format!("{shaders:?}"));
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return refuse(
                "only vertex, mesh, pixel and compute stages are translated",
                shaders,
            );
        }
        let mesh = find("mesh");
        if quad && compute.is_some() {
            return refuse("a quad mask variant of a compute pipeline", shaders);
        }
        // The variant's pixel stage where the pipeline has none.
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => Some(super::quad_mask_stage(first, fallback)?),
            _ => None,
        };
        // Each stage, and whether it runs its program's quad mask variant.
        let stages = if let Some(cs) = compute {
            vec![(cs, D3D12_SHADER_VISIBILITY_ALL, false)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH, false),
                (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
                (None, None) => return refuse("no vertex or mesh shader", shaders),
            };
            let mut stages = vec![first];
            stages.extend(find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, quad)));
            stages.extend(quad_stage.as_ref().map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, false)));
            stages
        };
        // Initialize the host D3D12 device before translating shaders so `shader_replace::apply`
        // (`host_if_initialized`) always observes live NVIDIA driver/Blackwell info on runtime
        // PSO builds while offline `larp translate` skips D3D12 initialization (#3256).
        let host = host()?;
        if mesh.is_some() && !host.mesh_shaders() {
            return refuse("the host GPU has no mesh shaders (or no shader model 6.6)", shaders);
        }
        fn translation(s: &Shader, quad: bool, fallback: bool) -> Option<&Translated> {
            if quad {
                s.quad_translated()
            } else if fallback && s.translated().is_some_and(|t| t.replaced) {
                s.unreplaced_translated()
            } else {
                s.translated()
            }
        }
        let can_fallback =
            !fallback && stages.iter().any(|&(s, _, q)| !q && s.translated().is_some_and(|t| t.replaced));
        for &(s, _, quad) in &stages {
            translation(s, quad, fallback)?;
        }
        let promote_aniso_16 = crate::sampler::aniso_16_active();

        let mut bound = Vec::new();
        let mut used_superset: Option<super::superset::SupersetKind> = None;
        let mut raw_root_blob: Vec<u8> = Vec::new();
        let mut root_blob_hash: [u64; 2] = [0; 2];
        let mut root_blob: Vec<u8> = Vec::new();

        if superset_root_sig {
            let kind = if compute.is_some() {
                super::superset::SupersetKind::Compute
            } else if mesh.is_some() {
                super::superset::SupersetKind::GraphicsMesh
            } else {
                super::superset::SupersetKind::GraphicsVertex
            };
            let mut mapped_stages = Vec::with_capacity(stages.len());
            let mut fallback_reason = None;
            for &(shader, visibility, quad) in &stages {
                let translated = translation(shader, quad, fallback)?;
                let t = &translated.host;
                match super::superset::map_stage(
                    kind,
                    visibility,
                    t.user_data_dwords(),
                    &t.root_cbvs,
                    &t.root_srvs,
                    &t.root_uavs,
                    t.static_samplers.len(),
                ) {
                    Ok(mapped) => mapped_stages.push(mapped),
                    Err(reason) => {
                        fallback_reason = Some(reason);
                        break;
                    }
                }
            }
            if let Some(reason) = fallback_reason {
                super::superset::record_fallback(reason);
                tracing::debug!(?shaders, ?kind, ?reason, "superset root signature: outlier fell back to bespoke");
            } else {
                match super::superset::serialized_superset_blob(kind, root_mode) {
                    Ok((bytes, hash)) => {
                        for (&(shader, _, quad), mapped) in stages.iter().zip(mapped_stages) {
                            let translated = translation(shader, quad, fallback)?;
                            let t = &translated.host;
                            let stage_fallback = fallback && !quad && shader.translated().is_some_and(|t| t.replaced);
                            let sampler_table = mapped.sampler_param.map(|param| {
                                let promoted: Vec<larp_shader::emit::StaticSampler> = t
                                    .static_samplers
                                    .iter()
                                    .map(|s| crate::sampler::promote_static_sampler(s, promote_aniso_16))
                                    .collect();
                                (param, super::superset::intern_sampler_list(&promoted))
                            });
                            bound.push(Stage {
                                shader: shader.clone(),
                                user_data: mapped.user_data,
                                root_cbvs: mapped.root_cbvs,
                                root_srvs: mapped.root_srvs,
                                root_uavs: mapped.root_uavs,
                                sampler_table,
                                walks_listed: !t.root_srvs.iter().any(|&s| larp_shader::emit::sites::is_rtas_slot(s))
                                    && u64::from_str_radix(&shader.hash, 16).is_ok_and(larp_shader::emit::sites::listed),
                                heap_structures: !stage_fallback && shader.heap_structures(),
                                quad,
                                fallback: stage_fallback,
                                plan: translated.plan(),
                            });
                        }
                        raw_root_blob = bytes;
                        root_blob_hash = hash;
                        root_blob = raw_root_blob.clone();
                        used_superset = Some(kind);
                        super::superset::record_hit(kind);
                    }
                    Err(e) => {
                        super::superset::record_serialize_fallback();
                        tracing::warn!(error = %e, ?shaders, ?kind, "superset root signature: serialize failed, falling back to bespoke");
                    }
                }
            }
        }

        if used_superset.is_none() {
            // The bespoke root signature the translated shaders' bindings define.
            let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
            // The ranges table parameters point at, alive until the root
            // signature is made.
            let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
            let mut samplers = Vec::new();
            // Where the driver keeps the static samplers (`super::samplers`).
            let mut places = Vec::new();
            for &(shader, visibility, quad) in &stages {
                let translated = translation(shader, quad, fallback)?;
                let t = &translated.host;
                let stage_fallback = fallback && !quad && shader.translated().is_some_and(|t| t.replaced);
                let mut stage = Stage {
                    shader: shader.clone(),
                    user_data: None,
                    root_cbvs: Vec::new(),
                    root_srvs: Vec::new(),
                    root_uavs: Vec::new(),
                    sampler_table: None,
                    walks_listed: !t.root_srvs.iter().any(|&s| larp_shader::emit::sites::is_rtas_slot(s))
                        && u64::from_str_radix(&shader.hash, 16).is_ok_and(larp_shader::emit::sites::listed),
                    heap_structures: !stage_fallback && shader.heap_structures(),
                    quad,
                    fallback: stage_fallback,
                    plan: translated.plan(),
                };
                let dwords = t.user_data_dwords();
                if dwords > 0 {
                    stage.user_data = Some((params.len() as u32, dwords));
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Constants: D3D12_ROOT_CONSTANTS {
                                ShaderRegister: 0,
                                RegisterSpace: USER_DATA_SPACE,
                                Num32BitValues: dwords,
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                }
                for (slots, kind, out) in [
                    (
                        &t.root_cbvs,
                        D3D12_ROOT_PARAMETER_TYPE_CBV,
                        &mut stage.root_cbvs,
                    ),
                    (
                        &t.root_srvs,
                        D3D12_ROOT_PARAMETER_TYPE_SRV,
                        &mut stage.root_srvs,
                    ),
                    (
                        &t.root_uavs,
                        D3D12_ROOT_PARAMETER_TYPE_UAV,
                        &mut stage.root_uavs,
                    ),
                ] {
                    for &slot in slots {
                        let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                        // A one-view table: the title's root UAVs, a view of
                        // the buffer's host copy whose size bounds the shader's
                        // writes, and our table lists (`SLOT_TABLES`), which the
                        // view of the scratch chunk bounds. Everything else is a
                        // root descriptor: the title's root SRVs and constant
                        // views, at their bytes in the host copy
                        // (`crate::draw`), and ours (the tables of strides and
                        // of raw view shifts, the directory of title memory by
                        // address and its fault notes, ray tracing's).
                        let tabled = if uav {
                            !(slot == larp_shader::emit::SLOT_FAULTS
                                || slot == larp_shader::emit::sites::SLOT_RT_COUNTS
                                || crate::rt::is_positions_slot(slot))
                        } else {
                            kind == D3D12_ROOT_PARAMETER_TYPE_SRV && slot == larp_shader::emit::SLOT_TABLES
                        };
                        if tabled {
                            ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                                RangeType: if uav {
                                    D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                                } else {
                                    D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                                },
                                NumDescriptors: 1,
                                BaseShaderRegister: u32::from(slot),
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: descriptor_range_flags(uav, slot, root_mode),
                                OffsetInDescriptorsFromTableStart: 0,
                            }));
                            let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
                            out.push((slot, params.len() as u32));
                            params.push(D3D12_ROOT_PARAMETER1 {
                                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                        NumDescriptorRanges: 1,
                                        pDescriptorRanges: range,
                                    },
                                },
                                ShaderVisibility: visibility,
                            });
                            continue;
                        }
                        out.push((slot, params.len() as u32));
                        params.push(D3D12_ROOT_PARAMETER1 {
                            ParameterType: kind,
                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                    ShaderRegister: u32::from(slot),
                                    RegisterSpace: ROOT_CBV_SPACE,
                                    Flags: root_descriptor_flags(kind, slot, root_mode),
                                },
                            },
                            ShaderVisibility: visibility,
                        });
                    }
                }
                let promoted: Vec<larp_shader::emit::StaticSampler> = t
                    .static_samplers
                    .iter()
                    .map(|s| crate::sampler::promote_static_sampler(s, promote_aniso_16))
                    .collect();
                places.extend(super::samplers::places(&host.device, &promoted));
                for (n, s) in promoted.iter().enumerate() {
                    samplers.push(D3D12_STATIC_SAMPLER_DESC {
                        Filter: D3D12_FILTER(s.filter as i32),
                        AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                        AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                        AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                        MipLODBias: s.mip_lod_bias,
                        MaxAnisotropy: s.max_anisotropy,
                        ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                        BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                        MinLOD: s.min_lod,
                        MaxLOD: s.max_lod,
                        ShaderRegister: n as u32,
                        RegisterSpace: SAMPLER_SPACE,
                        ShaderVisibility: visibility,
                    });
                }
                bound.push(stage);
            }
            let deny = crate::bubbles::unused_stage_denials(
                crate::bubbles::rootsig_deny_unused(),
                compute.is_some(),
                mesh.is_some(),
                g.is_some_and(|g| g.topology.0 == RECTANGLES),
                host.mesh_shaders(),
            );
            raw_root_blob = match serialize_root_signature(&params, &samplers, compute.is_some(), deny) {
                Ok(bytes) => bytes,
                Err(e) if can_fallback => {
                    tracing::warn!(
                        error = %e,
                        ?shaders,
                        "host root signature: refused with a shader replacement, retrying with the translation"
                    );
                    return Self::build(shaders, g, quad, root_mode, superset_root_sig, true);
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                    note_refusal(&e);
                    return None;
                }
            };
            root_blob_hash = hash_root_blob(&raw_root_blob);
            // Only names the cached blobs from here on.
            root_blob = raw_root_blob.clone();
            root_blob.extend(places);
        }
        let uses_superset_root = used_superset.is_some();
        let make_root = || -> windows::core::Result<ID3D12RootSignature> {
            match used_superset {
                Some(kind) => super::superset::cached_superset_root(&host.device, kind, root_mode, &raw_root_blob),
                None => create_or_intern_root_signature(&host.device, &raw_root_blob),
            }
        };
        let code = |i: usize| {
            stages.get(i).and_then(|&(s, _, quad)| translation(s, quad, fallback)).map_or(
                D3D12_SHADER_BYTECODE::default(),
                |t| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: t.host.dxil.as_ptr().cast(),
                    BytecodeLength: t.host.dxil.len(),
                },
            )
        };
        // The same code as bytes for the pipeline's name on disk, borrowed
        // (a stage's DXIL runs to hundreds of kilobytes).
        let dxil = |i: usize| code_slice(stages.get(i).and_then(|&(s, _, quad)| translation(s, quad, fallback)));
        if compute.is_some() {
            let root = match make_root() {
                Ok(root) => root,
                Err(e) if can_fallback => {
                    tracing::warn!(
                        error = %e,
                        ?shaders,
                        "host root signature: refused with a shader replacement, retrying with the translation"
                    );
                    return Self::build(shaders, g, quad, root_mode, superset_root_sig, true);
                }
                Err(e) => {
                    if let Some(kind) = used_superset {
                        tracing::warn!(error = %e, ?shaders, ?kind, "superset root signature: refused");
                    } else {
                        tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                    }
                    note_refusal(&e);
                    return None;
                }
            };
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: code(0),
                ..Default::default()
            };
            let name = super::blobs::name("compute", &root_blob, &[dxil(0)], "");
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let made = super::blobs::pipeline(
                &name,
                "compute",
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                |cached| unsafe {
                    host.device.CreateComputePipelineState(&*with_cached(&desc, cached, |d, c| d.CachedPSO = c))
                },
            );
            let pso = match made {
                Ok(pso) => pso,
                // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                Err(_) if super::blobs::passed_over() => return None,
                Err(e) if can_fallback => {
                    tracing::warn!(
                        error = %e,
                        ?shaders,
                        "host pipeline: refused with a shader replacement, retrying with the translation"
                    );
                    host.log_messages();
                    return Self::build(shaders, g, quad, root_mode, superset_root_sig, true);
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                    note_refusal(&e);
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: true,
                mesh: false,
                pso,
                root,
                root_blob_hash,
                uses_superset_root,
                stages: bound,
                name: format!("{shaders:?}"),
                timed_shaders: crate::sparse_time::targets(shaders),
                top_shaders: crate::sparse_time::register_top_pipeline(shaders),
                indirect_top_shaders: crate::sparse_time::register_top_indirect_compute(shaders),
                slots: 0,
                inputs: Vec::new(),
                rects: false,
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                card_name: std::sync::OnceLock::new(),
            });
        }
        let Some(g) = g else {
            return refuse("graphics state not kept (plain description)", shaders);
        };
        let depth_bounds = if g.depth_bounds {
            if host.depth_bounds() {
                true
            } else {
                static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "depth bounds test: a pipeline enables it and the host GPU does not support it, its draws pass \
                         at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        // The variant's sample mask: all enabled, the quad mask in its place.
        let sample_mask = if quad { u32::MAX } else { g.sample_mask };
        let state = if quad { format!("{} quad mask", g.describe()) } else { g.describe() };
        if mesh.is_some() {
            // "triangles": the stream names its topology (`mesh_pipeline`).
            let name = super::blobs::name("mesh triangles", &root_blob, &[dxil(0), dxil(1)], &state);
            if super::blobs::skip_if_on_disk(&name) {
                return None;
            }
            let root = match make_root() {
                Ok(root) => root,
                Err(e) if can_fallback => {
                    tracing::warn!(
                        error = %e,
                        ?shaders,
                        "host root signature: refused with a shader replacement, retrying with the translation"
                    );
                    return Self::build(shaders, Some(g), quad, root_mode, superset_root_sig, true);
                }
                Err(e) => {
                    if let Some(kind) = used_superset {
                        tracing::warn!(error = %e, ?shaders, ?kind, "superset root signature: refused");
                    } else {
                        tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                    }
                    note_refusal(&e);
                    return None;
                }
            };
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let pso = match mesh_pipeline(&host.device, &root, code(0), code(1), g, sample_mask, depth_bounds, &name) {
                Ok(pso) => pso,
                // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                Err(_) if super::blobs::passed_over() => return None,
                Err(e) if can_fallback => {
                    tracing::warn!(
                        error = %e,
                        ?shaders,
                        "host mesh pipeline: refused with a shader replacement, retrying with the translation"
                    );
                    host.log_messages();
                    return Self::build(shaders, Some(g), quad, root_mode, superset_root_sig, true);
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                    note_refusal(&e);
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host mesh pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: false,
                mesh: true,
                pso,
                root,
                root_blob_hash,
                uses_superset_root,
                stages: bound,
                name: format!("{shaders:?}"),
                timed_shaders: crate::sparse_time::targets(shaders),
                top_shaders: crate::sparse_time::register_top_pipeline(shaders),
                indirect_top_shaders: &[],
                slots: 0,
                inputs: Vec::new(),
                rects: false,
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                quad_stage: quad_stage.is_some(),
                card_name: std::sync::OnceLock::new(),
            });
        }

        // A pipeline the title makes for rectangles gets a geometry stage
        // that completes each one from the three vertices the vertex
        // shader made. Without it (refused here or by the host) the draws
        // fall back on what `draw` does for rectangles.
        let mut rect_gs = None;
        if g.topology.0 == RECTANGLES {
            let ps = stages.get(1).and_then(|&(s, _, quad)| translation(s, quad, fallback));
            let vs = &translation(stages[0].0, stages[0].2, fallback)?.host.dxil;
            match larp_shader::emit::rect_list_gs(vs, ps.map(|t| &t.host.dxil[..])) {
                Ok(gs) => rect_gs = Some(gs),
                Err(e) => tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back"),
            }
        }
        // A pipeline with the geometry stage has a name of its own on
        // disk; the others keep theirs.
        let name = |gs: Option<&Vec<u8>>| match gs {
            Some(gs) => super::blobs::name("graphics rectangles", &root_blob, &[dxil(0), dxil(1), &gs[..]], &state),
            None => super::blobs::name("graphics", &root_blob, &[dxil(0), dxil(1)], &state),
        };
        let primary_name = name(rect_gs.as_ref());
        let fallback_name = rect_gs.as_ref().map(|_| name(None));
        let early_skip = match fallback_name.as_deref() {
            Some(fallback) => super::blobs::skip_if_all_on_disk(&[&primary_name, fallback]),
            None => super::blobs::skip_if_on_disk(&primary_name),
        };
        if early_skip {
            return None;
        }
        let root = match make_root() {
            Ok(root) => root,
            Err(e) if can_fallback => {
                tracing::warn!(
                    error = %e,
                    ?shaders,
                    "host root signature: refused with a shader replacement, retrying with the translation"
                );
                return Self::build(shaders, Some(g), quad, root_mode, superset_root_sig, true);
            }
            Err(e) => {
                if let Some(kind) = used_superset {
                    tracing::warn!(error = %e, ?shaders, ?kind, "superset root signature: refused");
                } else {
                    tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                }
                note_refusal(&e);
                return None;
            }
        };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(0),
            PS: code(1),
            GS: rect_gs.as_ref().map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }
            }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: sample_mask,
            RasterizerState: g.rasterizer,
            DepthStencilState: g.depth,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: g.inputs.as_ptr(),
                NumElements: g.inputs.len() as u32,
            },
            IBStripCutValue: g.strip_cut,
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
            PrimitiveTopologyType: match g.topology.0 {
                RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                _ => g.topology,
            },
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            if depth_bounds {
                return graphics_depth_bounds_pipeline(&host.device, &root, desc, g.depth1(), name);
            }
            super::blobs::pipeline(
                name,
                "graphics",
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                |cached| unsafe {
                    host.device.CreateGraphicsPipelineState(&*with_cached(desc, cached, |d, c| d.CachedPSO = c))
                },
            )
        };
        // Before the host compiles it: a crash in the driver's compiler
        // leaves this line without the "made" line after it.
        tracing::trace!(?shaders, "host pipeline: creating");
        let made = with_rect_fallback(
            rect_gs.is_some(),
            |with_gs| {
                if !with_gs {
                    desc.GS = D3D12_SHADER_BYTECODE::default();
                }
                let target_name = if with_gs {
                    primary_name.as_str()
                } else {
                    fallback_name.as_deref().unwrap_or(primary_name.as_str())
                };
                make(&desc, target_name)
            },
            super::blobs::passed_over,
            || {
                tracing::warn!(?shaders, "host pipeline: refused with the rectangle geometry stage, made again without it");
                host.log_messages();
            },
        );
        let pso = match made {
            Fallback::Made(pso, with_gs) => {
                if !with_gs {
                    rect_gs = None;
                }
                pso
            }
            // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
            Fallback::PassedOver => return None,
            Fallback::Refused(e) if can_fallback => {
                tracing::warn!(
                    error = %e,
                    ?shaders,
                    "host pipeline: refused with a shader replacement, retrying with the translation"
                );
                host.log_messages();
                return Self::build(shaders, Some(g), quad, root_mode, superset_root_sig, true);
            }
            Fallback::Refused(e) => {
                tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                note_refusal(&e);
                host.log_messages();
                return None;
            }
        };
        tracing::trace!(?shaders, "host pipeline: made");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::trace!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host pipeline: graphics state"
        );
        Some(HostPipeline {
            compute: false,
            mesh: false,
            pso,
            root,
            root_blob_hash,
            uses_superset_root,
            stages: bound,
            name: format!("{shaders:?}"),
            timed_shaders: crate::sparse_time::targets(shaders),
            top_shaders: crate::sparse_time::register_top_pipeline(shaders),
            indirect_top_shaders: &[],
            slots: g.slots(),
            inputs: g.elements(),
            rects: rect_gs.is_some(),
            samples: g.samples.Count.max(1),
            sample_mask: g.sample_mask,
            quad_stage: quad_stage.is_some(),
            card_name: std::sync::OnceLock::new(),
            state: {
                let (d, r, b) = (&g.depth, &g.rasterizer, &g.blend.RenderTarget[0]);
                let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
                    format!(
                        "fail {} depth-fail {} pass {} func {}",
                        f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0
                    )
                };
                let bounds = if depth_bounds { " bounds true" } else { "" };
                format!(
                    "depth {} write {} func {}{bounds}; stencil {} read {:#x} write {:#x} front [{}] back [{}]; cull {} front-ccw {}; blend {} src {} dst {} op {} mask {:#x}",
                    d.DepthEnable.as_bool(),
                    d.DepthWriteMask.0,
                    d.DepthFunc.0,
                    d.StencilEnable.as_bool(),
                    d.StencilReadMask,
                    d.StencilWriteMask,
                    face(&d.FrontFace),
                    face(&d.BackFace),
                    r.CullMode.0,
                    r.FrontCounterClockwise.as_bool(),
                    b.BlendEnable.as_bool(),
                    b.SrcBlend.0,
                    b.DestBlend.0,
                    b.BlendOp.0,
                    b.RenderTargetWriteMask
                )
            },
        })
    }
}

/// The host's cached pipeline in `cached` (none: an empty one), as a
/// description or a stream gives it at creation (`pipeline::blobs`).
fn cached_pso(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |bytes| D3D12_CACHED_PIPELINE_STATE {
        pCachedBlob: bytes.as_ptr().cast(),
        CachedBlobSizeInBytes: bytes.len(),
    })
}

/// A copy of `desc` with `cached` set in it by `set` (`pipeline::blobs`).
/// Bit for bit, and never dropped: the description's root signature is a
/// borrowed pointer that neither copy releases.
fn with_cached<D>(
    desc: &D,
    cached: Option<&[u8]>,
    set: impl FnOnce(&mut D, D3D12_CACHED_PIPELINE_STATE),
) -> std::mem::ManuallyDrop<D> {
    // SAFETY: a plain description; the copy is never dropped (above).
    let mut copy = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(desc) });
    set(&mut copy, cached_pso(cached));
    copy
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    device: &ID3D12Device,
    stream: &mut S,
    name: &str,
    kind: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    /// The stream with a cached pipeline after its subobjects
    /// (`pipeline::blobs`).
    #[repr(C)]
    struct Cached<S> {
        stream: std::mem::ManuallyDrop<S>,
        cached: Sub<D3D12_CACHED_PIPELINE_STATE>,
    }
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(stream).cast(),
    };
    let cast;
    let device = match device2(device) {
        Some(device) => device,
        None => {
            cast = device.cast::<ID3D12Device2>()?;
            &cast
        }
    };
    super::blobs::pipeline(
        name,
        kind,
        |cached| match cached {
            // SAFETY: the stream holds whole subobjects pointing at live data.
            None => unsafe { device.CreatePipelineState(&desc) },
            Some(_) => {
                let mut with = Cached {
                    // SAFETY: subobjects of plain data and borrowed
                    // pointers, copied bit for bit and never dropped.
                    stream: std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&*stream) }),
                    cached: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, cached_pso(cached)),
                };
                let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of::<Cached<S>>(),
                    pPipelineStateSubobjectStream: std::ptr::from_mut(&mut with).cast(),
                };
                // SAFETY: as above; the cached blob outlives the call.
                unsafe { device.CreatePipelineState(&desc) }
            }
        },
    )
}

/// The host device's `ID3D12Device2`, asked of it once rather than at each
/// stream pipeline (mesh pipelines and those with the depth bounds test).
/// Shared between threads: D3D12 devices are free-threaded (as `make`'s
/// `Pending` relies on), and the binding marks the interface `Send + Sync`.
struct Device2(ID3D12Device2);

/// The `ID3D12Device2` of `device` if it is the device the first stream
/// pipeline was made on and has one; `None` for any other (a test's second
/// device), whose caller asks it afresh. The kept interface holds a
/// reference on that device, so its address is never reused by another.
fn device2(device: &ID3D12Device) -> Option<&'static ID3D12Device2> {
    use windows::core::Interface;
    static DEVICE2: OnceLock<(usize, Option<Device2>)> = OnceLock::new();
    let raw = device.as_raw() as usize;
    let (saved, device2) = DEVICE2.get_or_init(|| (raw, device.cast::<ID3D12Device2>().ok().map(Device2)));
    if *saved == raw { device2.as_ref().map(|d| &d.0) } else { None }
}

/// A graphics pipeline enabling the depth bounds test: `D3D12_GRAPHICS_PIPELINE_STATE_DESC`
/// has no field for `DepthBoundsTestEnable`, so it is created and loaded as a
/// pipeline-state stream with `DEPTH_STENCIL1`.
fn graphics_depth_bounds_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC1,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        vs: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC1>,
        input: Sub<D3D12_INPUT_LAYOUT_DESC>,
        strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    #[repr(C)]
    struct StreamGs {
        base: Stream,
        gs: Sub<D3D12_SHADER_BYTECODE>,
    }
    let targets = D3D12_RT_FORMAT_ARRAY {
        RTFormats: d.RTVFormats,
        NumRenderTargets: d.NumRenderTargets,
    };
    let base = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, d.VS),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, d.PS),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, d.BlendState),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, d.SampleMask),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, d.RasterizerState),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
        input: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, d.InputLayout),
        strip_cut: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, d.IBStripCutValue),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, d.PrimitiveTopologyType),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
        dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, d.DSVFormat),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, d.SampleDesc),
    };
    if d.GS.pShaderBytecode.is_null() {
        let mut stream = base;
        stream_pipeline(device, &mut stream, name, "graphics")
    } else {
        let mut stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        };
        stream_pipeline(device, &mut stream, name, "graphics")
    }
}

/// A mesh pipeline from the title's graphics state: the pipeline-state
/// stream form (no input layout).
///
/// The stream names a triangle topology, which D3D12 does not need for a
/// mesh shader but the debug layer wants to agree with the shader (1323).
/// The translation makes triangle mesh shaders only (`mesh_prologue`
/// refuses others).
fn mesh_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
    sample_mask: u32,
    depth_bounds: bool,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream<D> {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let build = |depth: Sub<_>| {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer),
            depth,
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    };
    if depth_bounds {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth1()),
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    } else {
        build(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth))
    }
}

/// The bytes of a stage's shader code, borrowed from its translation (none
/// for an absent stage): what [`HostPipeline::new`]'s `code` points the
/// description at.
fn code_slice(t: Option<&Translated>) -> &[u8] {
    t.map_or(&[], |t| &t.host.dxil[..])
}

/// Deterministic 128-bit content hash of a serialized D3D12 root signature blob.
pub(crate) fn hash_root_blob(bytes: &[u8]) -> [u64; 2] {
    let mut h0: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64);
    let mut h1: u64 = 0x8422_2325_cbf2_9ce4 ^ (bytes.len() as u64).rotate_left(32);
    for (i, &b) in bytes.iter().enumerate() {
        h0 ^= u64::from(b);
        h0 = h0.wrapping_mul(0x0000_0100_0000_01b3);
        h1 ^= u64::from(b).wrapping_add((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        h1 = h1.rotate_left(13).wrapping_mul(0xff51_afd7_ed55_8ccd);
    }
    h0 ^= h0 >> 33;
    h0 = h0.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h0 ^= h0 >> 33;
    h1 ^= h1 >> 33;
    h1 = h1.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h1 ^= h1 >> 33;
    [h0, h1]
}

fn serialize_root_signature(
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
    deny: D3D12_ROOT_SIGNATURE_FLAGS,
) -> windows::core::Result<Vec<u8>> {
    let input = if compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
                    | deny,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("host root signature: not serialized: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn borrowed_code_names_blobs_as_copied_code_did() {
        let vs: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
        let ps: Vec<u8> = (0..777u32).map(|i| (i * 7 % 13) as u8).collect();
        let copied = |code: Option<&[u8]>| -> Vec<u8> {
            let desc = code.map_or(D3D12_SHADER_BYTECODE::default(), |c| D3D12_SHADER_BYTECODE {
                pShaderBytecode: c.as_ptr().cast(),
                BytecodeLength: c.len(),
            });
            if desc.pShaderBytecode.is_null() {
                return Vec::new();
            }
            // SAFETY: points at `code`, alive here.
            unsafe { std::slice::from_raw_parts(desc.pShaderBytecode.cast::<u8>(), desc.BytecodeLength) }.to_vec()
        };
        let root = [9u8, 8, 7];
        let gs = [5u8; 33];
        for (kind, code, state) in [
            ("compute", vec![Some(&vs[..])], ""),
            ("graphics", vec![Some(&vs[..]), Some(&ps[..])], "state"),
            ("graphics", vec![Some(&vs[..]), None], "state"),
            ("mesh triangles", vec![Some(&ps[..]), Some(&vs[..])], "mesh state"),
        ] {
            let borrowed: Vec<&[u8]> = code.iter().map(|c| c.unwrap_or(&[])).collect();
            let copies: Vec<Vec<u8>> = code.iter().map(|&c| copied(c)).collect();
            let copies: Vec<&[u8]> = copies.iter().map(|c| &c[..]).collect();
            assert_eq!(
                super::super::blobs::name(kind, &root, &borrowed, state),
                super::super::blobs::name(kind, &root, &copies, state),
                "{kind}"
            );
            let mut with_gs = borrowed.clone();
            with_gs.push(&gs);
            let mut copies_gs = copies.clone();
            copies_gs.push(&gs);
            assert_eq!(
                super::super::blobs::name(kind, &root, &with_gs, state),
                super::super::blobs::name(kind, &root, &copies_gs, state),
            );
        }
        assert!(code_slice(None).is_empty());
    }
}

#[cfg(test)]
mod root_data_static_tests {
    use super::*;

    #[test]
    fn default_off_keeps_every_root_param_and_table_data_volatile() {
        assert_eq!(parse_root_data_static(None, false, false), RootDataStatic::Off);
        assert_eq!(parse_root_data_static(Some("0"), true, true), RootDataStatic::Off);
        assert_eq!(parse_root_data_static(Some("off"), true, false), RootDataStatic::Off);
        assert_eq!(parse_root_data_static(Some("bogus"), true, false), RootDataStatic::Off);
        for slot in [0u8, 1, larp_shader::emit::SLOT_TABLES, larp_shader::emit::SLOT_SHIFTS, larp_shader::emit::SLOT_MEMORY, larp_shader::emit::SLOT_STRIDES] {
            assert_eq!(
                descriptor_range_flags(false, slot, RootDataStatic::Off),
                D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
            );
            assert_eq!(
                descriptor_range_flags(true, slot, RootDataStatic::Off),
                D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
            );
            for kind in [
                D3D12_ROOT_PARAMETER_TYPE_CBV,
                D3D12_ROOT_PARAMETER_TYPE_SRV,
                D3D12_ROOT_PARAMETER_TYPE_UAV,
            ] {
                assert_eq!(
                    root_descriptor_flags(kind, slot, RootDataStatic::Off),
                    D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
                );
            }
        }
    }

    #[test]
    fn safe_and_all_promote_only_proven_readonly_slots_and_keep_uavs_memory_rtas_volatile() {
        assert_eq!(parse_root_data_static(Some("1"), false, false), RootDataStatic::Safe);
        assert_eq!(parse_root_data_static(Some("safe"), false, false), RootDataStatic::Safe);
        assert_eq!(parse_root_data_static(None, true, false), RootDataStatic::Safe);
        assert_eq!(parse_root_data_static(Some("all"), false, false), RootDataStatic::AllReadOnly);
        assert_eq!(parse_root_data_static(None, false, true), RootDataStatic::AllReadOnly);

        let static_desc = D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
        let volatile_desc = D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE;
        let static_range = D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE;
        let volatile_range = D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE;

        for mode in [RootDataStatic::Safe, RootDataStatic::AllReadOnly] {
            // Read-only CBVs and internal tables/shifts/strides promoted.
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_CBV, 0, mode), static_desc);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_CBV, 12, mode), static_desc);
            assert_eq!(descriptor_range_flags(false, larp_shader::emit::SLOT_TABLES, mode), static_range);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_SHIFTS, mode), static_desc);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_STRIDES, mode), static_desc);

            // UAVs (both tabled and direct), SLOT_MEMORY (t254), and SLOT_RTAS (t248..t251) stay DATA_VOLATILE!
            assert_eq!(descriptor_range_flags(true, 0, mode), volatile_range);
            assert_eq!(descriptor_range_flags(true, larp_shader::emit::SLOT_TABLES, mode), volatile_range);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, 0, mode), volatile_desc);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, larp_shader::emit::SLOT_FAULTS, mode), volatile_desc);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, larp_shader::emit::sites::SLOT_RT_COUNTS, mode), volatile_desc);
            assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_MEMORY, mode), volatile_desc);
            for rtas in larp_shader::emit::sites::SLOT_RTAS..larp_shader::emit::sites::SLOT_RTAS + larp_shader::emit::sites::RTAS_VIEWS {
                assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, rtas, mode), volatile_desc);
            }
        }

        // Title root SRVs (slot < SLOT_RTAS) stay DATA_VOLATILE in Safe and promote only in AllReadOnly.
        assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, 0, RootDataStatic::Safe), volatile_desc);
        assert_eq!(root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, 0, RootDataStatic::AllReadOnly), static_desc);
    }
}


#[cfg(test)]
mod ia_offset_tests {
    use super::*;

    /// Build a `GraphicsState` via stream subobject 12 (`INPUT_LAYOUT`) from
    /// `[semantic_index, format, input_slot, aligned_byte_offset, input_slot_class, step_rate]`.
    fn state_with(fields: &[[u32; 6]]) -> GraphicsState {
        let names: Vec<CString> = fields
            .iter()
            .map(|f| CString::new(format!("SEM{}", f[0])).unwrap())
            .collect();
        let descs: Vec<D3D12_INPUT_ELEMENT_DESC> = fields
            .iter()
            .zip(&names)
            .map(|(f, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: f[0],
                Format: DXGI_FORMAT(f[1] as i32),
                InputSlot: f[2],
                AlignedByteOffset: f[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
                InstanceDataStepRate: f[5],
            })
            .collect();
        let layout = D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: descs.as_ptr(),
            NumElements: descs.len() as u32,
        };
        let mut subobject = [0u64; 4];
        subobject[0] = 12;
        let mut graphics = GraphicsState::default();
        // SAFETY: `layout` sits at +8 of a valid 32-byte subobject buffer and `names`/`descs` outlive `read`.
        unsafe {
            subobject
                .as_mut_ptr()
                .cast::<u8>()
                .add(8)
                .cast::<D3D12_INPUT_LAYOUT_DESC>()
                .write_unaligned(layout);
            assert!(graphics.read(12, subobject.as_ptr().cast()));
        }
        graphics
    }

    const PER_VERTEX: u32 = 0;

    #[test]
    fn elements_keeps_the_offsets_of_valid_records() {
        let graphics = state_with(&[
            [0, 41, 0, 16, PER_VERTEX, 0],
            [1, 41, 0, D3D12_APPEND_ALIGNED_ELEMENT, PER_VERTEX, 0],
        ]);
        let elements = graphics.elements();
        assert_eq!(elements.len(), 2);
        assert_eq!(elements[0].offset, 16);
        assert_eq!(elements[1].offset, 20);
        assert_eq!(elements[0].slot, 0);
        assert_eq!(elements[1].slot, 0);
    }

    #[test]
    fn elements_saturates_the_running_offset_near_u32_max() {
        let graphics = state_with(&[
            [0, 41, 0, u32::MAX - 1, PER_VERTEX, 0],
            [1, 41, 0, D3D12_APPEND_ALIGNED_ELEMENT, PER_VERTEX, 0],
        ]);
        let elements = graphics.elements();
        assert_eq!(elements.len(), 2);
        assert_eq!(elements[0].offset, u32::MAX - 1);
        assert_eq!(elements[1].offset, u32::MAX);
    }
}


/// Maximum retained entries in the exact-byte per-device root-signature interner
/// (`LARP_ROOT_SIG_INTERN=1`). A full session creates ~200-600 distinct root layouts;
/// entries beyond this cap fall back to direct `CreateRootSignature` without eviction.
const ROOT_SIG_INTERN_CAP: usize = 4096;

fn parse_root_sig_intern(raw: Option<&str>) -> bool {
    raw.is_none_or(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn root_sig_intern_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_root_sig_intern(std::env::var("LARP_ROOT_SIG_INTERN").ok().as_deref());
        if on {
            tracing::info!(
                cap = ROOT_SIG_INTERN_CAP,
                "host root signatures: exact-byte per-device interning active (LARP_ROOT_SIG_INTERN=1)"
            );
        }
        on
    })
}

type RootKey = (usize, Vec<u8>);

struct RootInternState<V> {
    entries: std::collections::HashMap<RootKey, V>,
    flights: std::collections::HashMap<RootKey, Arc<std::sync::Mutex<()>>>,
}

impl<V> Default for RootInternState<V> {
    fn default() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            flights: std::collections::HashMap::new(),
        }
    }
}

struct RootSigInterner<V> {
    state: std::sync::Mutex<RootInternState<V>>,
    hits: std::sync::atomic::AtomicU64,
    creates: std::sync::atomic::AtomicU64,
    coalesced: std::sync::atomic::AtomicU64,
    cap_fallbacks: std::sync::atomic::AtomicU64,
}

// SAFETY: `ID3D12RootSignature` is a free-threaded COM object and all map mutations
// are synchronized under `self.state`.
unsafe impl<V> Send for RootSigInterner<V> {}
// SAFETY: as above.
unsafe impl<V> Sync for RootSigInterner<V> {}

impl<V: Clone> RootSigInterner<V> {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(RootInternState::default()),
            hits: std::sync::atomic::AtomicU64::new(0),
            creates: std::sync::atomic::AtomicU64::new(0),
            coalesced: std::sync::atomic::AtomicU64::new(0),
            cap_fallbacks: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn get_or_create<E>(
        &self,
        cap: usize,
        device_key: usize,
        bytes: &[u8],
        create: impl FnOnce(&[u8]) -> Result<V, E>,
    ) -> Result<V, E> {
        use std::sync::atomic::Ordering::Relaxed;
        let key: RootKey = (device_key, bytes.to_vec());
        let flight = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(found) = state.entries.get(&key) {
                self.hits.fetch_add(1, Relaxed);
                return Ok(found.clone());
            }
            if state.entries.len() >= cap {
                self.cap_fallbacks.fetch_add(1, Relaxed);
                drop(state);
                return create(bytes);
            }
            Arc::clone(
                state
                    .flights
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(std::sync::Mutex::new(()))),
            )
        };

        struct FlightDrop<'a, V> {
            interner: &'a RootSigInterner<V>,
            key: RootKey,
            flight: Option<Arc<std::sync::Mutex<()>>>,
        }
        impl<V> Drop for FlightDrop<'_, V> {
            fn drop(&mut self) {
                let mut state = self.interner.state.lock().unwrap_or_else(|e| e.into_inner());
                drop(self.flight.take());
                if state
                    .flights
                    .get(&self.key)
                    .is_some_and(|f| Arc::strong_count(f) == 1)
                {
                    state.flights.remove(&self.key);
                }
            }
        }
        let guard = FlightDrop {
            interner: self,
            key: key.clone(),
            flight: Some(flight),
        };
        let _flight_lock = guard
            .flight
            .as_deref()
            .expect("live flight")
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(found) = state.entries.get(&key) {
                self.hits.fetch_add(1, Relaxed);
                self.coalesced.fetch_add(1, Relaxed);
                return Ok(found.clone());
            }
            if state.entries.len() >= cap {
                self.cap_fallbacks.fetch_add(1, Relaxed);
                drop(state);
                return create(bytes);
            }
        }

        let created = create(bytes)?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.creates.fetch_add(1, Relaxed);
        if state.entries.len() < cap {
            state.entries.insert(key, created.clone());
        } else {
            self.cap_fallbacks.fetch_add(1, Relaxed);
        }
        Ok(created)
    }
}

static ROOT_SIG_INTERNER: std::sync::OnceLock<RootSigInterner<ID3D12RootSignature>> =
    std::sync::OnceLock::new();

fn create_or_intern_root_signature(
    device: &ID3D12Device,
    raw_root_blob: &[u8],
) -> windows::core::Result<ID3D12RootSignature> {
    if !root_sig_intern_enabled() {
        // SAFETY: `raw_root_blob` is a live serialized D3D12 root-signature buffer.
        return unsafe { device.CreateRootSignature(0, raw_root_blob) };
    }
    let interner = ROOT_SIG_INTERNER.get_or_init(RootSigInterner::new);
    let device_key = windows::core::Interface::as_raw(device) as usize;
    interner.get_or_create(ROOT_SIG_INTERN_CAP, device_key, raw_root_blob, |bytes| unsafe {
        device.CreateRootSignature(0, bytes)
    })
}

#[cfg(test)]
mod root_sig_intern_tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn root_sig_intern_defaults_on_and_parses_bool_tokens() {
        assert!(parse_root_sig_intern(None));
        for off in ["", "0", " 0 ", "off", "OFF", "false", "no", "invalid"] {
            assert!(!parse_root_sig_intern(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes"] {
            assert!(parse_root_sig_intern(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn interner_matches_exact_device_and_bytes_and_preserves_blob_naming_hashes() {
        let interner: RootSigInterner<Arc<usize>> = RootSigInterner::new();
        let next_id = AtomicUsize::new(1);
        let raw_a = b"serialized-root-a";
        let raw_b = b"serialized-root-b";
        let places = [1u8, 0, 0, 0, 2, 0, 0, 0];

        // Preimage proof: `hash_root_blob` and `root_blob` (+ sampler places) depend purely
        // on `raw_root_blob` + `places` and never on COM object interning.
        let hash_before = hash_root_blob(raw_a);
        let mut naming_blob = raw_a.to_vec();
        naming_blob.extend_from_slice(&places);
        let blob_name_before = super::super::blobs::name("compute", &naming_blob, &[b"dxil"], "");

        let r1 = interner
            .get_or_create::<&str>(16, 0x1000, raw_a, |_| Ok(Arc::new(next_id.fetch_add(1, Ordering::Relaxed))))
            .unwrap();
        let r2 = interner
            .get_or_create::<&str>(16, 0x1000, raw_a, |_| panic!("must hit interned root"))
            .unwrap();
        assert!(Arc::ptr_eq(&r1, &r2));

        // Distinct device pointer or distinct serialized bytes must NOT alias.
        let other_dev = interner
            .get_or_create::<&str>(16, 0x2000, raw_a, |_| Ok(Arc::new(next_id.fetch_add(1, Ordering::Relaxed))))
            .unwrap();
        let other_bytes = interner
            .get_or_create::<&str>(16, 0x1000, raw_b, |_| Ok(Arc::new(next_id.fetch_add(1, Ordering::Relaxed))))
            .unwrap();
        assert!(!Arc::ptr_eq(&r1, &other_dev));
        assert!(!Arc::ptr_eq(&r1, &other_bytes));

        assert_eq!(hash_root_blob(raw_a), hash_before);
        assert_eq!(
            super::super::blobs::name("compute", &naming_blob, &[b"dxil"], ""),
            blob_name_before
        );
    }

    #[test]
    fn interner_keeps_failures_retryable_and_falls_back_when_cap_reached() {
        let interner: RootSigInterner<u32> = RootSigInterner::new();
        let attempts = AtomicUsize::new(0);
        // First call fails -> not cached; retry succeeds -> cached.
        assert!(
            interner
                .get_or_create(2, 1, b"retry-root", |_| {
                    attempts.fetch_add(1, Ordering::Relaxed);
                    Err("transient failure")
                })
                .is_err()
        );
        let ok = interner
            .get_or_create::<&str>(2, 1, b"retry-root", |_| {
                attempts.fetch_add(1, Ordering::Relaxed);
                Ok(42)
            })
            .unwrap();
        assert_eq!(ok, 42);
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        assert_eq!(
            interner.get_or_create::<&str>(2, 1, b"retry-root", |_| panic!("must hit")).unwrap(),
            42
        );

        // Fill cap (2 entries total), then verify 3rd distinct key falls back cleanly without eviction.
        assert_eq!(interner.get_or_create::<&str>(2, 1, b"second-root", |_| Ok(77)).unwrap(), 77);
        let fallback_calls = AtomicUsize::new(0);
        for expected in [90u32, 91u32] {
            let v = interner
                .get_or_create::<&str>(2, 1, b"third-over-cap", |_| {
                    fallback_calls.fetch_add(1, Ordering::Relaxed);
                    Ok(expected)
                })
                .unwrap();
            assert_eq!(v, expected);
        }
        assert_eq!(fallback_calls.load(Ordering::Relaxed), 2);
        assert_eq!(interner.cap_fallbacks.load(Ordering::Relaxed), 2);
        // Existing interned keys remain resident.
        assert_eq!(interner.get_or_create::<&str>(2, 1, b"retry-root", |_| panic!("must hit")).unwrap(), 42);
        assert_eq!(interner.get_or_create::<&str>(2, 1, b"second-root", |_| panic!("must hit")).unwrap(), 77);
    }

    #[test]
    fn interner_coalesces_concurrent_misses_and_cleans_up_flights() {
        const THREADS: usize = 12;
        let interner = RootSigInterner::<Arc<u64>>::new();
        let start = Barrier::new(THREADS);
        let creates = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let (interner, start, creates) = (&interner, &start, &creates);
                scope.spawn(move || {
                    start.wait();
                    let val = interner
                        .get_or_create::<&str>(64, 0xABCD, b"shared-concurrent-blob", |_| {
                            creates.fetch_add(1, Ordering::Relaxed);
                            std::thread::sleep(Duration::from_millis(20));
                            Ok(Arc::new(0x1234_5678))
                        })
                        .unwrap();
                    assert_eq!(*val, 0x1234_5678);
                });
            }
        });
        assert_eq!(creates.load(Ordering::Relaxed), 1);
        assert_eq!(interner.creates.load(Ordering::Relaxed), 1);
        assert!(interner.coalesced.load(Ordering::Relaxed) >= 1);
        assert!(interner.state.lock().unwrap().flights.is_empty());
    }
}

#[cfg(test)]
mod replaced_packed_shifts_plan_tests {
    use super::*;

    fn translated(replaced: bool, packed_shifts: bool) -> crate::pipeline::Translated {
        crate::pipeline::Translated {
            host: larp_shader::emit::HostShader {
                stage: larp_shader::HwStage::Cs,
                dxil: Vec::new(),
                user_data: Vec::new(),
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: vec![larp_shader::emit::SLOT_TABLES],
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
                half_views: Vec::new(),
                half_accesses: 0,
                lds_meetings: [0; 2],
                constant_reads: Vec::new(),
                slot_views: Vec::new(),
                packed_shifts,
            },
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            threads: None,
            replaced,
            plan: std::sync::OnceLock::new(),
        }
    }

    #[test]
    fn the_plan_follows_the_settled_host_flag_for_replaced_and_translated_shaders() {
        assert!(Plan::of(&translated(true, true)).packed_shifts);
        assert!(!Plan::of(&translated(true, false)).packed_shifts);
        assert!(Plan::of(&translated(false, true)).packed_shifts);
        assert!(!Plan::of(&translated(false, false)).packed_shifts);
        assert!(translated(true, true).plan().packed_shifts);
    }
}
