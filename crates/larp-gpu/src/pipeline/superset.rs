//! Canonical Superset Root-Signature Unification (`LARP_SUPERSET_ROOT_SIG=1` /
//! Bank-1 `W9-SUPERSET-ROOT-SIG=1`).
//!
//! By default (`OFF`), every host pipeline builds a bespoke root signature from
//! its translated stages' exact bindings (preserving bit-exact Bank-0 blob cache
//! compatibility). Because shaders differ in user-data constant counts, optional
//! `t253`/`t255`/`t2`/`t3`/`t248..t251` slots, and per-stage immediate sampler
//! lists (`s0..sN space0`), bespoke root signatures force ~1,789 layout-distinct
//! `ID3D12RootSignature*` switches per frame, each invalidating every bound root
//! argument on the command list (`draw::Sent::begin`).
//!
//! When enabled, eligible pipelines share one of three canonical superset root
//! signatures (all strictly <= 64 D3D12 DWORDs and zero static samplers — moving
//! `s0..s11 space0` onto a 1-DWORD `D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER` table
//! populated once per unique sampler list in the bound host sampler heap):
//! - `Compute` (`CS_SUPER`): 17 params, 56 DWORDs (no IA flag).
//! - `GraphicsMesh` (`GFX_MESH_SUPER`): 10 params, 56 DWORDs (no IA flag).
//! - `GraphicsVertex` (`GFX_VS_SUPER`): 11 params, 60 DWORDs (with IA flag).
//!
//! Rare outlier pipelines whose bindings exceed the canonical schema cleanly fall
//! back to their bespoke root signature with zero visual or validation impact.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use larp_shader::emit::{
    ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_TABLES, StaticSampler, USER_DATA_SPACE, sites,
};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::host::{
    RootDataStatic, descriptor_range_flags, hash_root_blob, root_descriptor_flags,
};

/// Runtime env toggle (default OFF; `1`/`on`/`true` enables Superset on Bank 0).
pub(crate) const SUPERSET_ROOT_SIG_ENV: &str = "LARP_SUPERSET_ROOT_SIG";
/// Opt / second-bank PSO Bank-1 toggle name (`LARP_OPT_ACTIVE_B=W9-SUPERSET-ROOT-SIG=1`).
pub(crate) const SUPERSET_ROOT_SIG_OPT: &str = "W9-SUPERSET-ROOT-SIG";

/// D3D12 hard root-signature size limit in 32-bit DWORDs.
pub(crate) const D3D12_MAX_ROOT_DWORDS: u32 = 64;

/// Maximum immediate samplers (`s0..s<N-1> space0`) per stage in a canonical superset.
/// Corpus max across all 2,456 shaders is 9 (compute), 8 (pixel), 5 (mesh/vertex).
pub(crate) const SUPERSET_MAX_SAMPLERS: u32 = 12;

/// Per-stage `b0 space0` 32-bit root constant caps (all exceed full-corpus max + headroom).
pub(crate) const CS_USER_DATA_MAX: u32 = 26;
pub(crate) const MESH_USER_DATA_MAX: u32 = 20;
pub(crate) const VS_USER_DATA_MAX: u32 = 22;
pub(crate) const PS_USER_DATA_MAX: u32 = 24;

// --- Canonical parameter indices: Compute (`CS_SUPER`, 17 params, 56 DWORDs) ---
pub(crate) const CS_PARAM_USER_DATA: u32 = 0;
pub(crate) const CS_PARAM_SLOT_TABLES: u32 = 1;
pub(crate) const CS_PARAM_SAMPLERS: u32 = 2;
pub(crate) const CS_PARAM_SLOT_SHIFTS: u32 = 3;
pub(crate) const CS_PARAM_SLOT_STRIDES: u32 = 4;
pub(crate) const CS_PARAM_SLOT_MEMORY: u32 = 5;
pub(crate) const CS_PARAM_SLOT_FAULTS: u32 = 6;
pub(crate) const CS_PARAM_RTAS_0: u32 = 7;
pub(crate) const CS_PARAM_RTAS_1: u32 = 8;
pub(crate) const CS_PARAM_RTAS_2: u32 = 9;
pub(crate) const CS_PARAM_RTAS_3: u32 = 10;
pub(crate) const CS_PARAM_RT_POOL: u32 = 11;
pub(crate) const CS_PARAM_RT_INST_0: u32 = 12;
pub(crate) const CS_PARAM_RT_INST_1: u32 = 13;
pub(crate) const CS_PARAM_RT_INST_2: u32 = 14;
pub(crate) const CS_PARAM_RT_INST_3: u32 = 15;
pub(crate) const CS_PARAM_RT_COUNTS: u32 = 16;

// --- Canonical parameter indices: GraphicsMesh (`GFX_MESH_SUPER`, 10 params, 56 DWORDs) ---
pub(crate) const GFX_MESH_PARAM_MS_USER_DATA: u32 = 0;
pub(crate) const GFX_MESH_PARAM_PS_USER_DATA: u32 = 1;
pub(crate) const GFX_MESH_PARAM_MS_TABLES: u32 = 2;
pub(crate) const GFX_MESH_PARAM_PS_TABLES: u32 = 3;
pub(crate) const GFX_MESH_PARAM_MS_SAMPLERS: u32 = 4;
pub(crate) const GFX_MESH_PARAM_PS_SAMPLERS: u32 = 5;
pub(crate) const GFX_MESH_PARAM_SHIFTS: u32 = 6;
pub(crate) const GFX_MESH_PARAM_STRIDES: u32 = 7;
pub(crate) const GFX_MESH_PARAM_MS_T2: u32 = 8;
pub(crate) const GFX_MESH_PARAM_MS_T3: u32 = 9;

// --- Canonical parameter indices: GraphicsVertex (`GFX_VS_SUPER`, 11 params, 60 DWORDs) ---
pub(crate) const GFX_VS_PARAM_VS_USER_DATA: u32 = 0;
pub(crate) const GFX_VS_PARAM_PS_USER_DATA: u32 = 1;
pub(crate) const GFX_VS_PARAM_VS_TABLES: u32 = 2;
pub(crate) const GFX_VS_PARAM_PS_TABLES: u32 = 3;
pub(crate) const GFX_VS_PARAM_VS_SAMPLERS: u32 = 4;
pub(crate) const GFX_VS_PARAM_PS_SAMPLERS: u32 = 5;
pub(crate) const GFX_VS_PARAM_SHIFTS: u32 = 6;
pub(crate) const GFX_VS_PARAM_STRIDES: u32 = 7;
pub(crate) const GFX_VS_PARAM_VS_T0: u32 = 8;
pub(crate) const GFX_VS_PARAM_VS_T2: u32 = 9;
pub(crate) const GFX_VS_PARAM_VS_T3: u32 = 10;

/// Exact compile-time DWORD budgets of the three canonical supersets.
pub(crate) const CS_SUPER_DWORDS: u32 = CS_USER_DATA_MAX + 1 + 1 + 14 * 2;
pub(crate) const GFX_MESH_SUPER_DWORDS: u32 = MESH_USER_DATA_MAX + PS_USER_DATA_MAX + 4 + 4 * 2;
pub(crate) const GFX_VS_SUPER_DWORDS: u32 = VS_USER_DATA_MAX + PS_USER_DATA_MAX + 4 + 5 * 2;

const _: () = assert!(CS_SUPER_DWORDS == 56 && CS_SUPER_DWORDS <= D3D12_MAX_ROOT_DWORDS);
const _: () = assert!(GFX_MESH_SUPER_DWORDS == 56 && GFX_MESH_SUPER_DWORDS <= D3D12_MAX_ROOT_DWORDS);
const _: () = assert!(GFX_VS_SUPER_DWORDS == 60 && GFX_VS_SUPER_DWORDS <= D3D12_MAX_ROOT_DWORDS);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SupersetKind {
    Compute,
    GraphicsMesh,
    GraphicsVertex,
}

impl SupersetKind {
    pub(crate) const fn dword_budget(self) -> u32 {
        match self {
            SupersetKind::Compute => CS_SUPER_DWORDS,
            SupersetKind::GraphicsMesh => GFX_MESH_SUPER_DWORDS,
            SupersetKind::GraphicsVertex => GFX_VS_SUPER_DWORDS,
        }
    }
}

pub(crate) fn parse_superset_root_sig(env_val: Option<&str>, opt_enabled: bool) -> bool {
    if let Some(raw) = env_val {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("on")
                || trimmed.eq_ignore_ascii_case("yes")
            {
                return true;
            }
            if trimmed == "0"
                || trimmed.eq_ignore_ascii_case("false")
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("no")
            {
                return false;
            }
            tracing::warn!(
                value = %trimmed,
                "{SUPERSET_ROOT_SIG_ENV}: unknown value (expected 0|1|off|on); leaving off"
            );
            return false;
        }
    }
    opt_enabled
}

pub(crate) fn superset_root_sig_bank0() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let opt_on = larp_core::opts::enabled(SUPERSET_ROOT_SIG_OPT, false);
        let env_val = std::env::var(SUPERSET_ROOT_SIG_ENV).ok();
        let on = parse_superset_root_sig(env_val.as_deref(), opt_on);
        if on {
            tracing::info!(
                cs_dwords = CS_SUPER_DWORDS,
                gfx_mesh_dwords = GFX_MESH_SUPER_DWORDS,
                gfx_vs_dwords = GFX_VS_SUPER_DWORDS,
                max_samplers = SUPERSET_MAX_SAMPLERS,
                "superset root signatures: ON on bank 0 (CS={CS_SUPER_DWORDS}/64, GFX_MESH={GFX_MESH_SUPER_DWORDS}/64, GFX_VS={GFX_VS_SUPER_DWORDS}/64 DWORDs)"
            );
        }
        on
    })
}

#[inline]
pub(crate) fn superset_root_sig_any_active() -> bool {
    superset_root_sig_bank0() || super::dual::bank1_superset_root_sig()
}

/// Exact reason an outlier pipeline fell back from canonical superset to bespoke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FallbackReason {
    UserDataCap,
    SamplersCap,
    RootCbv,
    RootSrvSlot,
    RootUavSlot,
    StageVisibility,
}

/// Superset root parameter indices resolved for one pipeline stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MappedStage {
    pub(crate) user_data: Option<(u32, u32)>,
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    pub(crate) root_uavs: Vec<(u8, u32)>,
    pub(crate) sampler_param: Option<u32>,
}

/// Maps one stage's shader interface onto exact canonical superset parameter
/// indices, or returns `Err(FallbackReason)` if any binding exceeds the schema.
pub(crate) fn map_stage(
    kind: SupersetKind,
    visibility: D3D12_SHADER_VISIBILITY,
    user_data_dwords: u32,
    root_cbvs: &[u8],
    root_srvs: &[u8],
    root_uavs: &[u8],
    sampler_count: usize,
) -> Result<MappedStage, FallbackReason> {
    if !root_cbvs.is_empty() {
        return Err(FallbackReason::RootCbv);
    }
    if sampler_count > SUPERSET_MAX_SAMPLERS as usize {
        return Err(FallbackReason::SamplersCap);
    }

    let (ud_param, ud_cap, sampler_param) = match (kind, visibility) {
        (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL) => {
            (CS_PARAM_USER_DATA, CS_USER_DATA_MAX, CS_PARAM_SAMPLERS)
        }
        (SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_MESH) => {
            (GFX_MESH_PARAM_MS_USER_DATA, MESH_USER_DATA_MAX, GFX_MESH_PARAM_MS_SAMPLERS)
        }
        (SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_PIXEL) => {
            (GFX_MESH_PARAM_PS_USER_DATA, PS_USER_DATA_MAX, GFX_MESH_PARAM_PS_SAMPLERS)
        }
        (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_VERTEX) => {
            (GFX_VS_PARAM_VS_USER_DATA, VS_USER_DATA_MAX, GFX_VS_PARAM_VS_SAMPLERS)
        }
        (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_PIXEL) => {
            (GFX_VS_PARAM_PS_USER_DATA, PS_USER_DATA_MAX, GFX_VS_PARAM_PS_SAMPLERS)
        }
        _ => return Err(FallbackReason::StageVisibility),
    };

    if user_data_dwords > ud_cap {
        return Err(FallbackReason::UserDataCap);
    }
    let user_data = (user_data_dwords > 0).then_some((ud_param, user_data_dwords));
    let sampler_param = (sampler_count > 0).then_some(sampler_param);

    let mut mapped_srvs = Vec::with_capacity(root_srvs.len());
    for &slot in root_srvs {
        let param = match (kind, visibility, slot) {
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, SLOT_TABLES) => CS_PARAM_SLOT_TABLES,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, SLOT_SHIFTS) => CS_PARAM_SLOT_SHIFTS,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, SLOT_STRIDES) => CS_PARAM_SLOT_STRIDES,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, SLOT_MEMORY) => CS_PARAM_SLOT_MEMORY,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == sites::SLOT_RTAS => CS_PARAM_RTAS_0,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == sites::SLOT_RTAS + 1 => CS_PARAM_RTAS_1,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == sites::SLOT_RTAS + 2 => CS_PARAM_RTAS_2,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == sites::SLOT_RTAS + 3 => CS_PARAM_RTAS_3,

            (SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_MESH, SLOT_TABLES) => GFX_MESH_PARAM_MS_TABLES,
            (SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_PIXEL, SLOT_TABLES) => GFX_MESH_PARAM_PS_TABLES,
            (SupersetKind::GraphicsMesh, _, SLOT_SHIFTS) => GFX_MESH_PARAM_SHIFTS,
            (SupersetKind::GraphicsMesh, _, SLOT_STRIDES) => GFX_MESH_PARAM_STRIDES,
            (SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_MESH, 2) => GFX_MESH_PARAM_MS_T2,
            (SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_MESH, 3) => GFX_MESH_PARAM_MS_T3,

            (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_VERTEX, SLOT_TABLES) => GFX_VS_PARAM_VS_TABLES,
            (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_PIXEL, SLOT_TABLES) => GFX_VS_PARAM_PS_TABLES,
            (SupersetKind::GraphicsVertex, _, SLOT_SHIFTS) => GFX_VS_PARAM_SHIFTS,
            (SupersetKind::GraphicsVertex, _, SLOT_STRIDES) => GFX_VS_PARAM_STRIDES,
            (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_VERTEX, 0) => GFX_VS_PARAM_VS_T0,
            (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_VERTEX, 2) => GFX_VS_PARAM_VS_T2,
            (SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_VERTEX, 3) => GFX_VS_PARAM_VS_T3,

            _ => return Err(FallbackReason::RootSrvSlot),
        };
        mapped_srvs.push((slot, param));
    }

    let mut mapped_uavs = Vec::with_capacity(root_uavs.len());
    for &slot in root_uavs {
        let param = match (kind, visibility, slot) {
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, SLOT_FAULTS) => CS_PARAM_SLOT_FAULTS,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == crate::rt::SLOT_POOL => CS_PARAM_RT_POOL,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == crate::rt::SLOT_INSTANCES => CS_PARAM_RT_INST_0,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == crate::rt::SLOT_INSTANCES + 1 => CS_PARAM_RT_INST_1,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == crate::rt::SLOT_INSTANCES + 2 => CS_PARAM_RT_INST_2,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, s) if s == crate::rt::SLOT_INSTANCES + 3 => CS_PARAM_RT_INST_3,
            (SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, sites::SLOT_RT_COUNTS) => CS_PARAM_RT_COUNTS,
            _ => return Err(FallbackReason::RootUavSlot),
        };
        mapped_uavs.push((slot, param));
    }

    Ok(MappedStage {
        user_data,
        root_cbvs: Vec::new(),
        root_srvs: mapped_srvs,
        root_uavs: mapped_uavs,
        sampler_param,
    })
}

fn push_constants(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    dwords: u32,
    visibility: D3D12_SHADER_VISIBILITY,
) {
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

fn push_srv_table_slot(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    ranges: &mut Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    slot: u8,
    root_mode: RootDataStatic,
    visibility: D3D12_SHADER_VISIBILITY,
) {
    ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: u32::from(slot),
        RegisterSpace: ROOT_CBV_SPACE,
        Flags: descriptor_range_flags(false, slot, root_mode),
        OffsetInDescriptorsFromTableStart: 0,
    }));
    let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().expect("just pushed");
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
}

fn push_sampler_table(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    ranges: &mut Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    visibility: D3D12_SHADER_VISIBILITY,
) {
    // DESCRIPTORS_VOLATILE is mandatory: a shader binding s0..s1 only reads
    // slots [base..base+2), while subsequent lists may populate slots >= base+2
    // inside the 12-descriptor declared range without hazarding in-flight lists.
    ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
        NumDescriptors: SUPERSET_MAX_SAMPLERS,
        BaseShaderRegister: 0,
        RegisterSpace: SAMPLER_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE,
        OffsetInDescriptorsFromTableStart: 0,
    }));
    let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().expect("just pushed");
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
}

fn push_root_desc(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    kind: D3D12_ROOT_PARAMETER_TYPE,
    slot: u8,
    root_mode: RootDataStatic,
    visibility: D3D12_SHADER_VISIBILITY,
) {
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

/// Builds the exact D3D12 1.1 parameter list, backing descriptor ranges, and
/// root-signature flags for canonical `kind` under `root_mode`.
pub(crate) fn build_superset_desc(
    kind: SupersetKind,
    root_mode: RootDataStatic,
) -> (
    Vec<D3D12_ROOT_PARAMETER1>,
    Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    D3D12_ROOT_SIGNATURE_FLAGS,
) {
    let mut params = Vec::new();
    let mut ranges = Vec::new();
    let direct_heaps = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;

    let flags = match kind {
        SupersetKind::Compute => {
            let all = D3D12_SHADER_VISIBILITY_ALL;
            push_constants(&mut params, CS_USER_DATA_MAX, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_USER_DATA);
            push_srv_table_slot(&mut params, &mut ranges, SLOT_TABLES, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_SLOT_TABLES);
            push_sampler_table(&mut params, &mut ranges, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_SAMPLERS);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_SHIFTS, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_SLOT_SHIFTS);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_STRIDES, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_SLOT_STRIDES);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_MEMORY, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_SLOT_MEMORY);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_UAV, SLOT_FAULTS, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_SLOT_FAULTS);
            for k in 0..sites::RTAS_VIEWS {
                push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, sites::SLOT_RTAS + k, root_mode, all);
            }
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_RTAS_3);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_UAV, crate::rt::SLOT_POOL, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_RT_POOL);
            for k in 0..sites::RTAS_VIEWS {
                push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_UAV, crate::rt::SLOT_INSTANCES + k, root_mode, all);
            }
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_RT_INST_3);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_UAV, sites::SLOT_RT_COUNTS, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, CS_PARAM_RT_COUNTS);
            direct_heaps
        }
        SupersetKind::GraphicsMesh => {
            let ms = D3D12_SHADER_VISIBILITY_MESH;
            let ps = D3D12_SHADER_VISIBILITY_PIXEL;
            let all = D3D12_SHADER_VISIBILITY_ALL;
            push_constants(&mut params, MESH_USER_DATA_MAX, ms);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_MS_USER_DATA);
            push_constants(&mut params, PS_USER_DATA_MAX, ps);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_PS_USER_DATA);
            push_srv_table_slot(&mut params, &mut ranges, SLOT_TABLES, root_mode, ms);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_MS_TABLES);
            push_srv_table_slot(&mut params, &mut ranges, SLOT_TABLES, root_mode, ps);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_PS_TABLES);
            push_sampler_table(&mut params, &mut ranges, ms);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_MS_SAMPLERS);
            push_sampler_table(&mut params, &mut ranges, ps);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_PS_SAMPLERS);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_SHIFTS, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_SHIFTS);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_STRIDES, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_STRIDES);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, 2, root_mode, ms);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_MS_T2);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, 3, root_mode, ms);
            debug_assert_eq!(params.len() as u32 - 1, GFX_MESH_PARAM_MS_T3);
            // Mesh pipelines intentionally omit ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT.
            direct_heaps
        }
        SupersetKind::GraphicsVertex => {
            let vs = D3D12_SHADER_VISIBILITY_VERTEX;
            let ps = D3D12_SHADER_VISIBILITY_PIXEL;
            let all = D3D12_SHADER_VISIBILITY_ALL;
            push_constants(&mut params, VS_USER_DATA_MAX, vs);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_VS_USER_DATA);
            push_constants(&mut params, PS_USER_DATA_MAX, ps);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_PS_USER_DATA);
            push_srv_table_slot(&mut params, &mut ranges, SLOT_TABLES, root_mode, vs);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_VS_TABLES);
            push_srv_table_slot(&mut params, &mut ranges, SLOT_TABLES, root_mode, ps);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_PS_TABLES);
            push_sampler_table(&mut params, &mut ranges, vs);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_VS_SAMPLERS);
            push_sampler_table(&mut params, &mut ranges, ps);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_PS_SAMPLERS);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_SHIFTS, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_SHIFTS);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_STRIDES, root_mode, all);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_STRIDES);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, 0, root_mode, vs);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_VS_T0);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, 2, root_mode, vs);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_VS_T2);
            push_root_desc(&mut params, D3D12_ROOT_PARAMETER_TYPE_SRV, 3, root_mode, vs);
            debug_assert_eq!(params.len() as u32 - 1, GFX_VS_PARAM_VS_T3);
            D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT | direct_heaps
        }
    };

    (params, ranges, flags)
}

/// Computes the D3D12 root-signature DWORD cost directly from a parameter slice.
pub(crate) fn params_dword_cost(params: &[D3D12_ROOT_PARAMETER1]) -> u32 {
    params
        .iter()
        .map(|p| match p.ParameterType {
            // SAFETY: ParameterType selects the active union member.
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => unsafe { p.Anonymous.Constants.Num32BitValues },
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
            D3D12_ROOT_PARAMETER_TYPE_CBV
            | D3D12_ROOT_PARAMETER_TYPE_SRV
            | D3D12_ROOT_PARAMETER_TYPE_UAV => 2,
            _ => 0,
        })
        .sum()
}

/// Serializes one canonical superset root signature via D3D12 1.1.
pub(crate) fn serialize_superset(
    kind: SupersetKind,
    root_mode: RootDataStatic,
) -> windows::core::Result<Vec<u8>> {
    let (params, _ranges, flags) = build_superset_desc(kind, root_mode);
    debug_assert_eq!(params_dword_cost(&params), kind.dword_budget());
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: flags,
            },
        },
    };
    // SAFETY: `params` and `_ranges` stay live across the serialization call.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!(
                    ?kind,
                    ?root_mode,
                    "superset root signature: not serialized: {}",
                    String::from_utf8_lossy(text)
                );
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok(bytes.to_vec())
    }
}

/// Cached serialized blob + 128-bit content hash for `(SupersetKind, RootDataStatic)`.
pub(crate) fn serialized_superset_blob(
    kind: SupersetKind,
    root_mode: RootDataStatic,
) -> windows::core::Result<(Vec<u8>, [u64; 2])> {
    static BLOBS: Mutex<Option<HashMap<(SupersetKind, RootDataStatic), (Vec<u8>, [u64; 2])>>> =
        Mutex::new(None);
    {
        let guard = BLOBS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref().and_then(|m| m.get(&(kind, root_mode))) {
            return Ok(cached.clone());
        }
    }
    let bytes = serialize_superset(kind, root_mode)?;
    let hash = hash_root_blob(&bytes);
    let mut guard = BLOBS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard
        .get_or_insert_with(HashMap::new)
        .entry((kind, root_mode))
        .or_insert_with(|| (bytes, hash));
    Ok(entry.clone())
}

/// Shared COM `ID3D12RootSignature` cached per `(device_ptr, SupersetKind, RootDataStatic)`.
/// Returning a clone of the exact same COM object guarantees pointer equality
/// (`p.root.as_raw()`) across every PSO in the class so `draw::State::bind`
/// skips `Set*RootSignature` and preserves `draw::Sent` across PSO switches.
pub(crate) fn cached_superset_root(
    device: &ID3D12Device,
    kind: SupersetKind,
    root_mode: RootDataStatic,
    raw_blob: &[u8],
) -> windows::core::Result<ID3D12RootSignature> {
    static ROOTS: Mutex<Option<HashMap<(usize, SupersetKind, RootDataStatic), ID3D12RootSignature>>> =
        Mutex::new(None);
    let key = (device.as_raw() as usize, kind, root_mode);
    {
        let guard = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(root) = guard.as_ref().and_then(|m| m.get(&key)) {
            return Ok(root.clone());
        }
    }
    // SAFETY: `raw_blob` is a valid serialized D3D12 1.1 root signature.
    let created: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, raw_blob) }?;
    let mut guard = ROOTS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard
        .get_or_insert_with(HashMap::new)
        .entry(key)
        .or_insert(created);
    Ok(entry.clone())
}

// ----- Global interned static-sampler list registry (`s0..s<N-1> space0`) -----

/// Dense ID of a unique immediate-sampler list (`s0..s<N-1>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SamplerListId(pub(crate) u32);

/// Bit-exact canonical key of one `StaticSampler` (10 `u32` words; never NaN).
pub(crate) type SamplerKey = [u32; 10];

#[inline]
pub(crate) fn sampler_key(s: &StaticSampler) -> SamplerKey {
    [
        s.filter,
        s.address[0],
        s.address[1],
        s.address[2],
        s.mip_lod_bias.to_bits(),
        s.max_anisotropy,
        s.comparison,
        s.border,
        s.min_lod.to_bits(),
        s.max_lod.to_bits(),
    ]
}

/// Converts a canonical `SamplerKey` to its exact `D3D12_SAMPLER_DESC` for
/// `ID3D12Device::CreateSampler`.
pub(crate) fn sampler_desc_from_key(k: SamplerKey) -> D3D12_SAMPLER_DESC {
    let border_color = match k[7] {
        0 => [0.0, 0.0, 0.0, 0.0], // D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK
        1 => [0.0, 0.0, 0.0, 1.0], // D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK
        2 => [1.0, 1.0, 1.0, 1.0], // D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE
        _ => [0.0, 0.0, 0.0, 0.0],
    };
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER(k[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(k[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(k[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(k[3] as i32),
        MipLODBias: f32::from_bits(k[4]),
        MaxAnisotropy: k[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(k[6] as i32),
        BorderColor: border_color,
        MinLOD: f32::from_bits(k[8]),
        MaxLOD: f32::from_bits(k[9]),
    }
}

#[derive(Default)]
struct SamplerRegistry {
    lists: Vec<Vec<SamplerKey>>,
    by_keys: HashMap<Vec<SamplerKey>, SamplerListId>,
}

static SAMPLER_REGISTRY: Mutex<Option<SamplerRegistry>> = Mutex::new(None);
static INTERNED_SAMPLER_LISTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn intern_sampler_list(samplers: &[StaticSampler]) -> SamplerListId {
    let keys: Vec<SamplerKey> = samplers.iter().map(sampler_key).collect();
    let mut guard = SAMPLER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = guard.get_or_insert_with(SamplerRegistry::default);
    if let Some(&id) = reg.by_keys.get(&keys) {
        return id;
    }
    let id = SamplerListId(reg.lists.len() as u32);
    reg.lists.push(keys.clone());
    reg.by_keys.insert(keys, id);
    INTERNED_SAMPLER_LISTS.store(reg.lists.len() as u64, Relaxed);
    id
}

pub(crate) fn sampler_list_keys(id: SamplerListId) -> Vec<SamplerKey> {
    let guard = SAMPLER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|reg| reg.lists.get(id.0 as usize))
        .cloned()
        .unwrap_or_default()
}

// ----- Telemetry counters & summary -----

const ST_HIT_CS: usize = 0;
const ST_HIT_GFX_MESH: usize = 1;
const ST_HIT_GFX_VS: usize = 2;
const ST_FB_USER_DATA_CAP: usize = 3;
const ST_FB_SAMPLERS_CAP: usize = 4;
const ST_FB_ROOT_CBV: usize = 5;
const ST_FB_ROOT_SRV: usize = 6;
const ST_FB_ROOT_UAV: usize = 7;
const ST_FB_VISIBILITY: usize = 8;
const ST_FB_SERIALIZE: usize = 9;
const ST_COUNT: usize = 10;

static STATS: [AtomicU64; ST_COUNT] = [const { AtomicU64::new(0) }; ST_COUNT];
static MAX_SAMPLER_POOL_SLOTS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SupersetStats {
    pub(crate) hit_cs: u64,
    pub(crate) hit_gfx_mesh: u64,
    pub(crate) hit_gfx_vs: u64,
    pub(crate) fb_user_data_cap: u64,
    pub(crate) fb_samplers_cap: u64,
    pub(crate) fb_root_cbv: u64,
    pub(crate) fb_root_srv: u64,
    pub(crate) fb_root_uav: u64,
    pub(crate) fb_visibility: u64,
    pub(crate) fb_serialize: u64,
    pub(crate) sampler_lists_interned: u64,
    pub(crate) max_sampler_pool_slots: u64,
}

impl SupersetStats {
    #[inline]
    pub(crate) fn hits_total(self) -> u64 {
        self.hit_cs + self.hit_gfx_mesh + self.hit_gfx_vs
    }

    #[inline]
    pub(crate) fn fallbacks_total(self) -> u64 {
        self.fb_user_data_cap
            + self.fb_samplers_cap
            + self.fb_root_cbv
            + self.fb_root_srv
            + self.fb_root_uav
            + self.fb_visibility
            + self.fb_serialize
    }
}

pub(crate) fn record_hit(kind: SupersetKind) {
    let idx = match kind {
        SupersetKind::Compute => ST_HIT_CS,
        SupersetKind::GraphicsMesh => ST_HIT_GFX_MESH,
        SupersetKind::GraphicsVertex => ST_HIT_GFX_VS,
    };
    STATS[idx].fetch_add(1, Relaxed);
}

pub(crate) fn record_fallback(reason: FallbackReason) {
    let idx = match reason {
        FallbackReason::UserDataCap => ST_FB_USER_DATA_CAP,
        FallbackReason::SamplersCap => ST_FB_SAMPLERS_CAP,
        FallbackReason::RootCbv => ST_FB_ROOT_CBV,
        FallbackReason::RootSrvSlot => ST_FB_ROOT_SRV,
        FallbackReason::RootUavSlot => ST_FB_ROOT_UAV,
        FallbackReason::StageVisibility => ST_FB_VISIBILITY,
    };
    STATS[idx].fetch_add(1, Relaxed);
}

pub(crate) fn record_serialize_fallback() {
    STATS[ST_FB_SERIALIZE].fetch_add(1, Relaxed);
}

pub(crate) fn note_sampler_pool_used(slots: u32) {
    MAX_SAMPLER_POOL_SLOTS.fetch_max(u64::from(slots), Relaxed);
}

pub(crate) fn stats_snapshot() -> SupersetStats {
    SupersetStats {
        hit_cs: STATS[ST_HIT_CS].load(Relaxed),
        hit_gfx_mesh: STATS[ST_HIT_GFX_MESH].load(Relaxed),
        hit_gfx_vs: STATS[ST_HIT_GFX_VS].load(Relaxed),
        fb_user_data_cap: STATS[ST_FB_USER_DATA_CAP].load(Relaxed),
        fb_samplers_cap: STATS[ST_FB_SAMPLERS_CAP].load(Relaxed),
        fb_root_cbv: STATS[ST_FB_ROOT_CBV].load(Relaxed),
        fb_root_srv: STATS[ST_FB_ROOT_SRV].load(Relaxed),
        fb_root_uav: STATS[ST_FB_ROOT_UAV].load(Relaxed),
        fb_visibility: STATS[ST_FB_VISIBILITY].load(Relaxed),
        fb_serialize: STATS[ST_FB_SERIALIZE].load(Relaxed),
        sampler_lists_interned: INTERNED_SAMPLER_LISTS.load(Relaxed),
        max_sampler_pool_slots: MAX_SAMPLER_POOL_SLOTS.load(Relaxed),
    }
}

pub(crate) fn log_summary(tag: &str) {
    let s = stats_snapshot();
    if !superset_root_sig_any_active() && s.hits_total() == 0 && s.fallbacks_total() == 0 {
        return;
    }
    let total = s.hits_total() + s.fallbacks_total();
    let hit_pct = if total > 0 {
        (s.hits_total() as f64) * 100.0 / (total as f64)
    } else {
        0.0
    };
    tracing::info!(
        superset_hit_psos = s.hits_total(),
        superset_fallback_psos = s.fallbacks_total(),
        superset_hit_pct = format_args!("{hit_pct:.2}%"),
        hit_cs = s.hit_cs,
        hit_gfx_mesh = s.hit_gfx_mesh,
        hit_gfx_vs = s.hit_gfx_vs,
        fb_user_data_cap = s.fb_user_data_cap,
        fb_samplers_cap = s.fb_samplers_cap,
        fb_root_cbv = s.fb_root_cbv,
        fb_root_srv = s.fb_root_srv,
        fb_root_uav = s.fb_root_uav,
        fb_visibility = s.fb_visibility,
        fb_serialize = s.fb_serialize,
        sampler_lists_interned = s.sampler_lists_interned,
        max_sampler_pool_slots = s.max_sampler_pool_slots,
        "{tag}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vis_compatible(param_vis: D3D12_SHADER_VISIBILITY, stage_vis: D3D12_SHADER_VISIBILITY) -> bool {
        param_vis == D3D12_SHADER_VISIBILITY_ALL || param_vis == stage_vis
    }

    /// Structural proof: every index returned by `map_stage` points to the exact
    /// matching D3D12 root parameter (type, register, space, visibility, bounds).
    fn assert_mapping_matches_desc(
        kind: SupersetKind,
        stage_vis: D3D12_SHADER_VISIBILITY,
        root_mode: RootDataStatic,
        user_data_dwords: u32,
        root_srvs: &[u8],
        root_uavs: &[u8],
        sampler_count: usize,
    ) {
        let (params, _ranges, _flags) = build_superset_desc(kind, root_mode);
        let mapped = map_stage(kind, stage_vis, user_data_dwords, &[], root_srvs, root_uavs, sampler_count)
            .expect("expected superset fit");

        if user_data_dwords == 0 {
            assert_eq!(mapped.user_data, None);
        } else {
            let (idx, dw) = mapped.user_data.expect("user_data param");
            assert_eq!(dw, user_data_dwords);
            let p = &params[idx as usize];
            assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
            assert!(vis_compatible(p.ShaderVisibility, stage_vis));
            unsafe {
                assert_eq!(p.Anonymous.Constants.ShaderRegister, 0);
                assert_eq!(p.Anonymous.Constants.RegisterSpace, USER_DATA_SPACE);
                assert!(p.Anonymous.Constants.Num32BitValues >= dw);
            }
        }

        assert_eq!(mapped.root_srvs.len(), root_srvs.len());
        for (&expected_slot, &(slot, idx)) in root_srvs.iter().zip(&mapped.root_srvs) {
            assert_eq!(slot, expected_slot);
            let p = &params[idx as usize];
            assert!(vis_compatible(p.ShaderVisibility, stage_vis));
            if slot == SLOT_TABLES {
                assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE);
                unsafe {
                    assert_eq!(p.Anonymous.DescriptorTable.NumDescriptorRanges, 1);
                    let r = &*p.Anonymous.DescriptorTable.pDescriptorRanges;
                    assert_eq!(r.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
                    assert_eq!(r.NumDescriptors, 1);
                    assert_eq!(r.BaseShaderRegister, u32::from(SLOT_TABLES));
                    assert_eq!(r.RegisterSpace, ROOT_CBV_SPACE);
                    assert_eq!(r.Flags, descriptor_range_flags(false, SLOT_TABLES, root_mode));
                }
            } else {
                assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_SRV);
                unsafe {
                    assert_eq!(p.Anonymous.Descriptor.ShaderRegister, u32::from(slot));
                    assert_eq!(p.Anonymous.Descriptor.RegisterSpace, ROOT_CBV_SPACE);
                    assert_eq!(
                        p.Anonymous.Descriptor.Flags,
                        root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot, root_mode)
                    );
                }
            }
        }

        assert_eq!(mapped.root_uavs.len(), root_uavs.len());
        for (&expected_slot, &(slot, idx)) in root_uavs.iter().zip(&mapped.root_uavs) {
            assert_eq!(slot, expected_slot);
            let p = &params[idx as usize];
            assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_UAV);
            assert!(vis_compatible(p.ShaderVisibility, stage_vis));
            unsafe {
                assert_eq!(p.Anonymous.Descriptor.ShaderRegister, u32::from(slot));
                assert_eq!(p.Anonymous.Descriptor.RegisterSpace, ROOT_CBV_SPACE);
                assert_eq!(p.Anonymous.Descriptor.Flags, D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE);
            }
        }

        if sampler_count == 0 {
            assert_eq!(mapped.sampler_param, None);
        } else {
            let idx = mapped.sampler_param.expect("sampler table param");
            let p = &params[idx as usize];
            assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE);
            assert!(vis_compatible(p.ShaderVisibility, stage_vis));
            unsafe {
                assert_eq!(p.Anonymous.DescriptorTable.NumDescriptorRanges, 1);
                let r = &*p.Anonymous.DescriptorTable.pDescriptorRanges;
                assert_eq!(r.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER);
                assert_eq!(r.NumDescriptors, SUPERSET_MAX_SAMPLERS);
                assert_eq!(r.BaseShaderRegister, 0);
                assert_eq!(r.RegisterSpace, SAMPLER_SPACE);
                assert_eq!(r.Flags, D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE);
            }
        }
    }

    #[test]
    fn parse_superset_env_and_opt_precedence() {
        assert!(!parse_superset_root_sig(None, false));
        assert!(parse_superset_root_sig(None, true));
        assert!(parse_superset_root_sig(Some("1"), false));
        assert!(parse_superset_root_sig(Some(" on "), false));
        assert!(parse_superset_root_sig(Some("TRUE"), false));
        assert!(!parse_superset_root_sig(Some("0"), true));
        assert!(!parse_superset_root_sig(Some("off"), true));
        assert!(!parse_superset_root_sig(Some("false"), true));
        assert!(!parse_superset_root_sig(Some("bogus"), true));
        assert!(parse_superset_root_sig(Some("   "), true));
    }

    #[test]
    fn all_three_supersets_fit_under_64_dwords_and_serialize_via_d3d12() {
        for kind in [
            SupersetKind::Compute,
            SupersetKind::GraphicsMesh,
            SupersetKind::GraphicsVertex,
        ] {
            let mut blobs = Vec::new();
            for mode in [RootDataStatic::Off, RootDataStatic::Safe, RootDataStatic::AllReadOnly] {
                let (params, _ranges, flags) = build_superset_desc(kind, mode);
                let cost = params_dword_cost(&params);
                assert_eq!(cost, kind.dword_budget(), "{kind:?} {mode:?}");
                assert!(cost <= D3D12_MAX_ROOT_DWORDS, "{kind:?} cost {cost} > 64");
                let has_ia = (flags.0 & D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT.0) != 0;
                assert_eq!(
                    has_ia,
                    kind == SupersetKind::GraphicsVertex,
                    "{kind:?} IA flag legality"
                );
                let bytes = serialize_superset(kind, mode)
                    .unwrap_or_else(|e| panic!("D3D12SerializeVersionedRootSignature failed for {kind:?} {mode:?}: {e}"));
                assert!(!bytes.is_empty(), "{kind:?} {mode:?} produced empty blob");
                blobs.push(bytes);
            }
            // Off vs Safe must differ in serialized bytes (t252/t253/t255 volatility flags);
            // Graphics AllReadOnly also differs from Safe (t0/t2/t3 title root SRV flags).
            assert_ne!(blobs[0], blobs[1], "{kind:?}: Off vs Safe blobs must differ");
            if kind != SupersetKind::Compute {
                assert_ne!(blobs[1], blobs[2], "{kind:?}: Safe vs AllReadOnly blobs must differ");
            }
        }
    }

    #[test]
    fn superset_stage_mappings_match_d3d12_descriptor_params_exactly() {
        for mode in [RootDataStatic::Off, RootDataStatic::Safe, RootDataStatic::AllReadOnly] {
            assert_mapping_matches_desc(
                SupersetKind::Compute,
                D3D12_SHADER_VISIBILITY_ALL,
                mode,
                22,
                &[
                    SLOT_TABLES,
                    SLOT_SHIFTS,
                    SLOT_STRIDES,
                    SLOT_MEMORY,
                    sites::SLOT_RTAS,
                    sites::SLOT_RTAS + 1,
                    sites::SLOT_RTAS + 2,
                    sites::SLOT_RTAS + 3,
                ],
                &[
                    SLOT_FAULTS,
                    crate::rt::SLOT_POOL,
                    crate::rt::SLOT_INSTANCES,
                    crate::rt::SLOT_INSTANCES + 1,
                    crate::rt::SLOT_INSTANCES + 2,
                    crate::rt::SLOT_INSTANCES + 3,
                    sites::SLOT_RT_COUNTS,
                ],
                9,
            );
            assert_mapping_matches_desc(
                SupersetKind::GraphicsMesh,
                D3D12_SHADER_VISIBILITY_MESH,
                mode,
                18,
                &[2, 3, SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
                &[],
                5,
            );
            assert_mapping_matches_desc(
                SupersetKind::GraphicsMesh,
                D3D12_SHADER_VISIBILITY_PIXEL,
                mode,
                22,
                &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
                &[],
                8,
            );
            assert_mapping_matches_desc(
                SupersetKind::GraphicsVertex,
                D3D12_SHADER_VISIBILITY_VERTEX,
                mode,
                21,
                &[0, 2, 3, SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
                &[],
                5,
            );
            assert_mapping_matches_desc(
                SupersetKind::GraphicsVertex,
                D3D12_SHADER_VISIBILITY_PIXEL,
                mode,
                0,
                &[],
                &[],
                0,
            );
        }

        // Shared VISIBILITY_ALL params for t253 and t255 produce identical indices across stage 0 and PS.
        let ms = map_stage(
            SupersetKind::GraphicsMesh,
            D3D12_SHADER_VISIBILITY_MESH,
            14,
            &[],
            &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
            &[],
            1,
        )
        .unwrap();
        let ps = map_stage(
            SupersetKind::GraphicsMesh,
            D3D12_SHADER_VISIBILITY_PIXEL,
            16,
            &[],
            &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
            &[],
            2,
        )
        .unwrap();
        assert_ne!(ms.user_data.unwrap().0, ps.user_data.unwrap().0);
        assert_ne!(ms.sampler_param, ps.sampler_param);
        assert_ne!(ms.root_srvs[0].1, ps.root_srvs[0].1); // t252 per-stage
        assert_eq!(ms.root_srvs[1].1, ps.root_srvs[1].1); // t253 shared ALL
        assert_eq!(ms.root_srvs[2].1, ps.root_srvs[2].1); // t255 shared ALL
    }

    #[test]
    fn outlier_shaders_fall_back_cleanly_with_exact_reason() {
        assert_eq!(
            map_stage(SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, CS_USER_DATA_MAX + 1, &[], &[], &[], 0),
            Err(FallbackReason::UserDataCap)
        );
        assert_eq!(
            map_stage(SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, 8, &[], &[], &[], (SUPERSET_MAX_SAMPLERS + 1) as usize),
            Err(FallbackReason::SamplersCap)
        );
        assert_eq!(
            map_stage(SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, 8, &[2], &[], &[], 0),
            Err(FallbackReason::RootCbv)
        );
        assert_eq!(
            map_stage(SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_MESH, 16, &[], &[7], &[], 0),
            Err(FallbackReason::RootSrvSlot)
        );
        assert_eq!(
            map_stage(SupersetKind::GraphicsVertex, D3D12_SHADER_VISIBILITY_PIXEL, 16, &[], &[2], &[], 0),
            Err(FallbackReason::RootSrvSlot)
        );
        assert_eq!(
            map_stage(SupersetKind::Compute, D3D12_SHADER_VISIBILITY_ALL, 8, &[], &[], &[4], 0),
            Err(FallbackReason::RootUavSlot)
        );
        assert_eq!(
            map_stage(SupersetKind::GraphicsMesh, D3D12_SHADER_VISIBILITY_VERTEX, 8, &[], &[], &[], 0),
            Err(FallbackReason::StageVisibility)
        );
    }

    #[test]
    fn sampler_interning_dedups_and_preserves_border_colors() {
        let s0 = StaticSampler {
            filter: 0x15,
            address: [3, 3, 3],
            mip_lod_bias: -0.5,
            max_anisotropy: 1,
            comparison: 1,
            border: 0,
            min_lod: 0.0,
            max_lod: 12.0,
        };
        let s1 = StaticSampler { border: 1, ..s0 };
        let s2 = StaticSampler { border: 2, ..s0 };
        let id_a = intern_sampler_list(&[s0, s1, s2]);
        let id_b = intern_sampler_list(&[s0, s1, s2]);
        let id_c = intern_sampler_list(&[s0, s2]);
        assert_eq!(id_a, id_b);
        assert_ne!(id_a, id_c);
        let keys = sampler_list_keys(id_a);
        assert_eq!(keys.len(), 3);
        assert_eq!(sampler_desc_from_key(keys[0]).BorderColor, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(sampler_desc_from_key(keys[1]).BorderColor, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(sampler_desc_from_key(keys[2]).BorderColor, [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(sampler_desc_from_key(keys[0]).MipLODBias, -0.5);
    }

    #[test]
    fn superset_blob_names_never_collide_with_bespoke_blob_names() {
        let superset_blob = serialize_superset(SupersetKind::Compute, RootDataStatic::Off).unwrap();
        let bespoke_name = super::super::blobs::name("compute", b"bespoke-root", &[b"dxil"], "");
        let super_name = super::super::blobs::name("compute", &superset_blob, &[b"dxil"], "");
        assert_ne!(bespoke_name, super_name);

        let superset_safe = serialize_superset(SupersetKind::Compute, RootDataStatic::Safe).unwrap();
        let super_safe_name = super::super::blobs::name("compute", &superset_safe, &[b"dxil"], "");
        assert_ne!(super_name, super_safe_name);
    }
}
