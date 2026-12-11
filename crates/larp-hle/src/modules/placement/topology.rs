//! Pure, topology-driven CPU-Set & thread-placement solver for Zen 5 V-Cache
//! single-CCD 8C/16T V-Cache, asymmetric dual-CCD V-Cache (`9950X3D`), symmetric
//! dual-CCD (`5900X` / `9950X`), and Intel hybrid (`P+E`) processors.
//!
//! Solves three orthogonal placement policies without hardcoded core counts:
//! 1. **Single-CCD / V-Cache / P-core domain selection** (preserving `#1223`
//!    for symmetric multi-CCD chips with `>= 14` LPs per L3 while fixing the
//!    single-CCD 8C/16T no-op and isolating `d3dbg`'s spare LP).
//! 2. **`W10C-DPC-SHIELD-CPUSETS` (`LARP_DPC_SHIELD=1`)**: shields latency-critical
//!    render, relay, and submit threads from physical Core 0 (`LP0`/`LP1`, default
//!    Windows kernel ISR/DPC target) via `SetThreadSelectedCpuSets` while leaving
//!    Core 0 available to OS and general/background threads.
//! 3. **`W2-001` / `LARP_CORES=smt`**: places frame-critical render, submit, relay,
//!    subrender recording, and hot guest pool threads onto primary physical-core
//!    hardware threads (excluding Core 0 when `DPC_SHIELD=1`), and places
//!    background/streaming/compile/audio helpers onto SMT sibling LPs (+ lower
//!    cores), excluding `d3dbg`'s dedicated D3D12 background LP (`LP15` on 8C/16T).

/// One logical processor entry combined from `GetSystemCpuSetInformation` and
/// `GetLogicalProcessorInformationEx` (`RelationCache` L3 byte size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuSetNode {
    /// Windows CPU Set ID (`SYSTEM_CPU_SET_INFORMATION.CpuSet.Id`).
    pub id: u32,
    /// Processor group (`0` for standard `<= 64` LP gaming systems).
    pub group: u16,
    /// Logical processor index within `group` (`0..64`).
    pub lp: u8,
    /// Physical core identifier within `group` (`CpuSet.CoreIndex`).
    pub core_index: u8,
    /// Last-level cache domain index (`CpuSet.LastLevelCacheIndex`).
    pub llc_index: u8,
    /// Efficiency class (`0` on homogeneous AMD; higher = P-core on Intel hybrid).
    pub efficiency_class: u8,
    /// L3 cache capacity in bytes covering this core (`0` if unknown).
    pub l3_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PhysicalCore {
    core_index: u8,
    llc_index: u8,
    efficiency_class: u8,
    l3_bytes: u64,
    /// `(lp, cpu_set_id)` sorted ascending by `lp`: `lps[0]` is the primary
    /// hardware thread; `lps[1..]` are SMT siblings.
    lps: Vec<(u8, u32)>,
    mask: u64,
}

/// Solved CPU-set and affinity masks for a given topology and active flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopologyPlan {
    /// All allowed group-0 logical processors.
    pub allowed_mask: u64,
    /// Selected best core domain (V-Cache CCD on 9950X3D, P-cores on Intel,
    /// single 96 MiB CCD on 8C/16T, union of both 12-LP CCDs on 12C/24T).
    pub best_domain_mask: u64,
    /// Lower efficiency class or non-selected CCD LPs (`0` on single-CCD & symmetric dual-CCD).
    pub lower_domain_mask: u64,
    /// Physical Core 0 LPs where Windows routes default NDIS/NVMe/USB/GPU DPCs.
    pub dpc_core_mask: u64,
    /// Dedicated spare LP chosen by `larp_gpu::d3dbg` (`LP15` on 8C/16T,
    /// `LP31` on 9950X3D / 14900K, `LP23` on 5900X).
    pub d3dbg_lp: Option<u8>,
    pub d3dbg_mask: u64,
    /// True when all allowed cores belong to one domain (`lower_domain_mask == 0`).
    pub is_single_domain: bool,
    /// Whether DPC shielding actively excluded `dpc_core_mask` from critical sets.
    pub dpc_shield_applied: bool,
    /// Whether `CORES=smt` actively split primaries vs siblings/lower cores.
    pub smt_split_applied: bool,
    /// CPU Set IDs for latency-critical render, relay, and submit threads
    /// (and subrender/hot-pool threads when `smt_split_applied` is true).
    pub critical_cpu_sets: Vec<u32>,
    pub critical_mask: u64,
    /// Primary LP indices for round-robin `SetThreadIdealProcessor` on critical threads.
    pub critical_ideal_lps: Vec<u8>,
    /// CPU Set IDs for general guest threads (subrender/job pools when `smt_split`
    /// is off, or non-critical guest pools when `smt_split` is on).
    pub guest_general_cpu_sets: Vec<u32>,
    pub guest_general_mask: u64,
    /// CPU Set IDs for background host helpers (`dstorage`, `larp-pipelines*`,
    /// `XMA`/audio). Non-empty when `smt_split_applied` is true.
    pub background_cpu_sets: Vec<u32>,
    pub background_mask: u64,
    /// Human-readable one-line summary for startup / window-flip diagnostics.
    pub summary: String,
}

/// Selects the exact spare LP that `larp_gpu::d3dbg` pins `D3D Background Thread`
/// workers onto: lowest `efficiency_class`, then highest `(core_index, lp)`.
pub fn select_d3dbg_lp(nodes: &[CpuSetNode]) -> Option<u8> {
    let min_eff = nodes.iter().map(|n| n.efficiency_class).min()?;
    nodes
        .iter()
        .filter(|n| n.efficiency_class == min_eff)
        .max_by_key(|n| (n.core_index, n.lp))
        .map(|n| n.lp)
}

/// Pure topology solver parameterized by `console_processors` (`14` on Scarlett),
/// `dpc_shield` (`LARP_DPC_SHIELD=1`), and `smt_split` (`LARP_CORES=smt`).
pub fn solve_topology(
    raw_nodes: &[CpuSetNode],
    allowed_mask: u64,
    console_processors: usize,
    dpc_shield: bool,
    smt_split: bool,
) -> Option<TopologyPlan> {
    let mut nodes: Vec<CpuSetNode> = raw_nodes
        .iter()
        .copied()
        .filter(|n| n.group == 0 && n.lp < 64 && ((allowed_mask >> n.lp) & 1) == 1)
        .collect();
    if nodes.is_empty() {
        return None;
    }
    nodes.sort_unstable_by_key(|n| (n.lp, n.id));
    nodes.dedup_by_key(|n| n.lp);

    let d3dbg_lp = select_d3dbg_lp(&nodes);
    let d3dbg_mask = d3dbg_lp.map_or(0, |lp| 1u64 << lp);

    // Group logical processors into physical cores by `core_index`.
    let mut core_ids: Vec<u8> = nodes.iter().map(|n| n.core_index).collect();
    core_ids.sort_unstable();
    core_ids.dedup();

    let mut cores: Vec<PhysicalCore> = core_ids
        .into_iter()
        .filter_map(|cid| {
            let mut lps: Vec<(u8, u32)> = nodes
                .iter()
                .filter(|n| n.core_index == cid)
                .map(|n| (n.lp, n.id))
                .collect();
            if lps.is_empty() {
                return None;
            }
            lps.sort_unstable_by_key(|&(lp, _)| lp);
            let mask = lps.iter().fold(0u64, |acc, &(lp, _)| acc | (1u64 << lp));
            let first_node = nodes.iter().find(|n| n.core_index == cid)?;
            let l3_bytes = nodes
                .iter()
                .filter(|n| n.core_index == cid)
                .map(|n| n.l3_bytes)
                .max()
                .unwrap_or(0);
            Some(PhysicalCore {
                core_index: cid,
                llc_index: first_node.llc_index,
                efficiency_class: first_node.efficiency_class,
                l3_bytes,
                lps,
                mask,
            })
        })
        .collect();

    // Order physical cores by their lowest LP index (Core 0 with LP0 comes first).
    cores.sort_unstable_by_key(|c| c.lps[0].0);
    if cores.is_empty() {
        return None;
    }

    let effective_allowed = cores.iter().fold(0u64, |m, c| m | c.mask);
    let dpc_core_index = cores[0].core_index;
    let dpc_core_mask = cores[0].mask;

    // 1. Highest efficiency class (P-cores on hybrid Intel; all cores on AMD).
    let max_eff = cores.iter().map(|c| c.efficiency_class).max()?;
    let top_eff_cores: Vec<&PhysicalCore> = cores
        .iter()
        .filter(|c| c.efficiency_class == max_eff)
        .collect();

    // 2. Largest L3 cache size within the top efficiency class (96 MiB V-Cache CCD
    //    over 32 MiB standard CCD on 9950X3D).
    let max_l3 = top_eff_cores.iter().map(|c| c.l3_bytes).max().unwrap_or(0);
    let max_l3_cores: Vec<&PhysicalCore> = top_eff_cores
        .into_iter()
        .filter(|c| c.l3_bytes == max_l3)
        .collect();

    // 3. Preserve #1223 symmetric multi-CCD steering: if multiple disjoint LLC
    //    domains share `max_l3`, pick the lowest-LP domain only if it alone can
    //    host all `console_processors` (e.g. 9950X 16 LPs >= 14; 5900X 12 LPs < 14
    //    keeps both CCDs).
    let mut llc_domains: Vec<(u8, u64)> = Vec::new();
    for c in &max_l3_cores {
        if let Some(entry) = llc_domains.iter_mut().find(|(llc, _)| *llc == c.llc_index) {
            entry.1 |= c.mask;
        } else {
            llc_domains.push((c.llc_index, c.mask));
        }
    }
    llc_domains.sort_unstable_by_key(|&(_, m)| m.trailing_zeros());

    let best_domain_mask = if llc_domains.len() > 1
        && let Some(&(_, single_ccd)) = llc_domains
            .iter()
            .find(|&&(_, m)| m.count_ones() as usize >= console_processors)
    {
        single_ccd
    } else {
        llc_domains.iter().fold(0u64, |acc, &(_, m)| acc | m)
    };

    let best_cores: Vec<&PhysicalCore> = cores
        .iter()
        .filter(|c| c.mask & best_domain_mask != 0)
        .collect();
    let lower_domain_mask = effective_allowed & !best_domain_mask;
    let is_single_domain = lower_domain_mask == 0;

    // 4. DPC Shield: exclude Core 0 from latency-critical threads when >= 4 best
    //    physical cores exist (leaving 7 physical cores / 14 LPs on 8C/16T).
    let dpc_shield_applied = dpc_shield
        && best_cores.len() >= 4
        && best_cores.iter().any(|c| c.core_index == dpc_core_index);

    let shielded_best_cores: Vec<&PhysicalCore> = best_cores
        .iter()
        .copied()
        .filter(|c| !(dpc_shield_applied && c.core_index == dpc_core_index))
        .collect();

    let has_best_smt = shielded_best_cores.iter().any(|c| c.lps.len() >= 2);
    let smt_split_applied = smt_split && (has_best_smt || lower_domain_mask != 0);

    // Helper to extract CPU Set IDs in ascending LP order for any LP bitmask.
    let sets_for_mask = |mask: u64| -> Vec<u32> {
        nodes
            .iter()
            .filter(|n| ((mask >> n.lp) & 1) == 1)
            .map(|n| n.id)
            .collect()
    };

    let (critical_mask, critical_ideal_lps, guest_general_mask, background_mask) =
        if smt_split_applied {
            // Primary LPs of (DPC-shielded) best physical cores.
            let (mut crit_mask, mut ideals) = (0u64, Vec::new());
            if has_best_smt {
                for c in &shielded_best_cores {
                    let primary_lp = c.lps[0].0;
                    if Some(primary_lp) != d3dbg_lp || shielded_best_cores.len() <= 1 {
                        crit_mask |= 1u64 << primary_lp;
                        ideals.push(primary_lp);
                    }
                }
            } else {
                // SMT disabled in BIOS, but lower_cores exist (e.g. hybrid P+E without HT).
                for c in &shielded_best_cores {
                    let primary_lp = c.lps[0].0;
                    crit_mask |= c.mask;
                    ideals.push(primary_lp);
                }
            }

            // Background & non-critical guest pools use SMT siblings of ALL best cores
            // (so Core 0's sibling LP1 stays productive while Core 0's primary LP0 is
            // left untouched for Windows DPCs when dpc_shield_applied!) plus lower_cores,
            // excluding d3dbg_lp whenever at least one other background LP exists.
            let mut bg_raw = lower_domain_mask;
            for c in &best_cores {
                for &(sib_lp, _) in c.lps.iter().skip(1) {
                    bg_raw |= 1u64 << sib_lp;
                }
                if !dpc_shield_applied && c.core_index == dpc_core_index && c.lps.len() == 1 {
                    // Single-threaded core fallback: never steal a primary critical LP.
                }
            }
            bg_raw &= !crit_mask;
            if dpc_shield_applied {
                // Keep primary LP of Core 0 strictly free for kernel ISRs/DPCs.
                let dpc_primary = cores[0].lps[0].0;
                bg_raw &= !(1u64 << dpc_primary);
            }
            let bg_without_d3dbg = bg_raw & !d3dbg_mask;
            let bg_mask = if bg_without_d3dbg != 0 {
                bg_without_d3dbg
            } else {
                bg_raw
            };
            (crit_mask, ideals, bg_mask, bg_mask)
        } else {
            // `CORES=fast` (with or without `DPC_SHIELD=1`).
            let shielded_mask = shielded_best_cores.iter().fold(0u64, |m, c| m | c.mask);
            // Keep critical frame/render/relay/submit threads off `d3dbg_lp` (`LP15`
            // on 8C/16T) whenever `d3dbg_lp` falls inside `shielded_mask` and >= 8 LPs remain.
            let without_d3dbg = shielded_mask & !d3dbg_mask;
            let crit_mask = if d3dbg_mask & shielded_mask != 0 && without_d3dbg.count_ones() >= 8 {
                without_d3dbg
            } else {
                shielded_mask
            };
            let ideals: Vec<u8> = shielded_best_cores
                .iter()
                .map(|c| c.lps[0].0)
                .filter(|&lp| ((crit_mask >> lp) & 1) == 1)
                .collect();

            // General guest threads stay within `best_domain_mask` (minus `d3dbg_lp` on
            // single-CCD >= 8-LP chips so `LP0`/`LP1` remain usable by non-critical threads
            // while `d3dbg`'s `LP15` stays isolated).
            let gen_without_d3dbg = best_domain_mask & !d3dbg_mask;
            let guest_gen = if d3dbg_mask & best_domain_mask != 0 && gen_without_d3dbg.count_ones() >= 8 {
                gen_without_d3dbg
            } else {
                best_domain_mask
            };
            (crit_mask, ideals, guest_gen, 0)
        };

    let critical_cpu_sets = sets_for_mask(critical_mask);
    let guest_general_cpu_sets = sets_for_mask(guest_general_mask);
    let background_cpu_sets = sets_for_mask(background_mask);

    let summary = format!(
        "cores={} best_lps={} lower_lps={} single_domain={} dpc_shield={} smt_split={} \
         critical=[{}] guest_gen=[{}] bg=[{}] dpc_core=[{}] d3dbg=[{}]",
        cores.len(),
        best_domain_mask.count_ones(),
        lower_domain_mask.count_ones(),
        is_single_domain,
        dpc_shield_applied,
        smt_split_applied,
        format_mask(critical_mask),
        format_mask(guest_general_mask),
        format_mask(background_mask),
        format_mask(dpc_core_mask),
        format_mask(d3dbg_mask),
    );

    Some(TopologyPlan {
        allowed_mask: effective_allowed,
        best_domain_mask,
        lower_domain_mask,
        dpc_core_mask,
        d3dbg_lp,
        d3dbg_mask,
        is_single_domain,
        dpc_shield_applied,
        smt_split_applied,
        critical_cpu_sets,
        critical_mask,
        critical_ideal_lps,
        guest_general_cpu_sets,
        guest_general_mask,
        background_cpu_sets,
        background_mask,
        summary,
    })
}

/// Formats an LP bitmask into compact range notation (`"2, 4, 6"` or `"2-14"`).
pub fn format_mask(mask: u64) -> String {
    if mask == 0 {
        return "none".to_owned();
    }
    let mut out: Vec<String> = Vec::new();
    let mut n = 0u32;
    while n < 64 {
        if (mask >> n) & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && (mask >> n) & 1 == 1 {
            n += 1;
        }
        if n - 1 == first {
            out.push(format!("{first}"));
        } else {
            out.push(format!("{first}-{}", n - 1));
        }
    }
    out.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    /// Single-CCD 8C/16T 3D V-Cache CPU: single 96 MiB L3, 1 efficiency class.
    fn topo_single_ccd_8c16t() -> Vec<CpuSetNode> {
        (0u8..16)
            .map(|lp| CpuSetNode {
                id: 0x100 + u32::from(lp),
                group: 0,
                lp,
                core_index: lp / 2,
                llc_index: 0,
                efficiency_class: 0,
                l3_bytes: 96 * MIB,
            })
            .collect()
    }

    /// Ryzen 9 9950X3D: 16C/32T, 2 CCDs — CCD0 (cores 0..7, LP 0..15) has 96 MiB 3D V-Cache,
    /// CCD1 (cores 8..15, LP 16..31) has 32 MiB standard L3.
    fn topo_9950x3d() -> Vec<CpuSetNode> {
        (0u8..32)
            .map(|lp| {
                let ccd = lp / 16;
                CpuSetNode {
                    id: 0x100 + u32::from(lp),
                    group: 0,
                    lp,
                    core_index: lp / 2,
                    llc_index: ccd,
                    efficiency_class: 0,
                    l3_bytes: if ccd == 0 { 96 * MIB } else { 32 * MIB },
                }
            })
            .collect()
    }

    /// Symmetric dual-CCD 12C/24T, 2 symmetric CCDs — CCD0 (LP 0..11, 32 MiB)
    /// and CCD1 (LP 12..23, 32 MiB), 12 LPs per CCD (< 14 console processors).
    fn topo_5900x() -> Vec<CpuSetNode> {
        (0u8..24)
            .map(|lp| {
                let ccd = lp / 12;
                CpuSetNode {
                    id: 0x100 + u32::from(lp),
                    group: 0,
                    lp,
                    core_index: lp / 2,
                    llc_index: ccd,
                    efficiency_class: 0,
                    l3_bytes: 32 * MIB,
                }
            })
            .collect()
    }

    /// Intel Core i9-14900K hybrid: 8 P-cores (16T, LP 0..15, efficiency_class=1) +
    /// 16 E-cores (16T, LP 16..31, efficiency_class=0), shared 36 MiB L3.
    fn topo_intel_hybrid_8p16e() -> Vec<CpuSetNode> {
        let mut out = Vec::with_capacity(32);
        for lp in 0u8..16 {
            out.push(CpuSetNode {
                id: 0x100 + u32::from(lp),
                group: 0,
                lp,
                core_index: lp / 2,
                llc_index: 0,
                efficiency_class: 1,
                l3_bytes: 36 * MIB,
            });
        }
        for e in 0u8..16 {
            let lp = 16 + e;
            out.push(CpuSetNode {
                id: 0x100 + u32::from(lp),
                group: 0,
                lp,
                core_index: 8 + e,
                llc_index: 0,
                efficiency_class: 0,
                l3_bytes: 36 * MIB,
            });
        }
        out
    }

    #[test]
    fn single_ccd_8c16t_fixes_blindspot_and_partitions_all_16_lps() {
        let nodes = topo_single_ccd_8c16t();

        // 1. Baseline fast (dpc=false, smt=false): single domain recognized, d3dbg LP15 isolated!
        let fast = solve_topology(&nodes, 0xFFFF, 14, false, false).unwrap();
        assert!(fast.is_single_domain);
        assert_eq!(fast.best_domain_mask, 0xFFFF);
        assert_eq!(fast.lower_domain_mask, 0);
        assert_eq!(fast.dpc_core_mask, 0b11);
        assert_eq!(fast.d3dbg_lp, Some(15));
        assert_eq!(fast.critical_mask, 0x7FFF); // LP 0..=14 (shields LP15 reserved by d3dbg!)

        // 2. DPC shield only (dpc=true, smt=false): keeps render/relay/submit off Core 0 (LP0/1)
        //    AND off d3dbg LP15 -> LP 2..=14 (13 LPs), while general threads can still use LP 0..=14.
        let shielded = solve_topology(&nodes, 0xFFFF, 14, true, false).unwrap();
        assert!(shielded.dpc_shield_applied);
        assert!(!shielded.smt_split_applied);
        assert_eq!(shielded.critical_mask, 0x7FFC); // LP 2..=14
        assert_eq!(shielded.critical_mask & 0b11, 0);
        assert_eq!(shielded.critical_mask & (1 << 15), 0);
        assert_eq!(shielded.guest_general_mask, 0x7FFF); // LP 0..=14 stays open to non-critical

        // 3. SMT split only (dpc=false, smt=true): 8 primary LPs (0,2..14) vs 7 siblings (1,3..13) + LP15 d3dbg.
        let smt = solve_topology(&nodes, 0xFFFF, 14, false, true).unwrap();
        assert!(!smt.dpc_shield_applied);
        assert!(smt.smt_split_applied);
        assert_eq!(smt.critical_mask, 0x5555); // LP 0,2,4,6,8,10,12,14
        assert_eq!(smt.background_mask, 0x2AAA); // LP 1,3,5,7,9,11,13 (excludes LP15!)
        assert_eq!(smt.critical_mask & smt.background_mask, 0);
        assert_eq!(smt.background_mask & (1 << 15), 0);

        // 4. Full 8C/16T single-CCD partition (dpc=true, smt=true): exact 4-way partition of all 16 LPs!
        //    LP0 = kernel DPCs; LP 2,4,6,8,10,12,14 = critical primaries;
        //    LP 1,3,5,7,9,11,13 = background SMT siblings; LP15 = d3dbg!
        let both = solve_topology(&nodes, 0xFFFF, 14, true, true).unwrap();
        assert!(both.dpc_shield_applied);
        assert!(both.smt_split_applied);
        assert_eq!(both.critical_mask, 0x5554);
        assert_eq!(both.critical_ideal_lps, vec![2, 4, 6, 8, 10, 12, 14]);
        assert_eq!(both.background_mask, 0x2AAA);
        assert_eq!(both.d3dbg_mask, 0x8000);
        assert_eq!(
            (1u64 << 0) | both.critical_mask | both.background_mask | both.d3dbg_mask,
            0xFFFF
        );
        assert_eq!(both.critical_mask & both.background_mask, 0);
    }

    #[test]
    fn ryzen_9950x3d_asymmetric_vcache_steers_critical_to_ccd0_and_bg_to_siblings_plus_ccd1() {
        let nodes = topo_9950x3d();
        let plan = solve_topology(&nodes, 0xFFFF_FFFF, 14, true, true).unwrap();
        assert!(!plan.is_single_domain);
        assert_eq!(plan.best_domain_mask, 0x0000_FFFF); // 96 MiB V-Cache CCD0
        assert_eq!(plan.lower_domain_mask, 0xFFFF_0000); // 32 MiB CCD1
        assert_eq!(plan.d3dbg_lp, Some(31));
        assert_eq!(plan.critical_mask, 0x0000_5554); // CCD0 shielded primaries LP 2,4,6,8,10,12,14
        // Background gets CCD0 siblings (LP 1,3,5,7,9,11,13,15 = 0xAAAA) + CCD1 (LP 16..=30 = 0x7FFF_0000).
        assert_eq!(plan.background_mask, 0x7FFF_AAAA);
        assert_eq!(plan.background_mask & (1 << 31), 0);
        assert_eq!(plan.background_mask & 1, 0); // LP0 stays free for DPCs
    }

    #[test]
    fn ryzen_5900x_dual_12lp_ccd_unions_both_ccds_and_applies_dpc_and_smt() {
        let nodes = topo_5900x();
        let plan = solve_topology(&nodes, 0x00FF_FFFF, 14, true, true).unwrap();
        assert!(plan.is_single_domain); // Both 12-LP CCDs unioned because 12 < 14
        assert_eq!(plan.best_domain_mask, 0x00FF_FFFF);
        assert_eq!(plan.d3dbg_lp, Some(23));
        // 11 shielded primary LPs across Cores 1..=11: LP 2,4,6,8,10,12,14,16,18,20,22
        assert_eq!(plan.critical_mask, 0x0055_5554);
        // 11 SMT siblings across Cores 0..=10 (LP 1,3..21), excluding LP23 (d3dbg) and LP0 (DPC)
        assert_eq!(plan.background_mask, 0x002A_AAAA);
        assert_eq!(plan.critical_mask & plan.background_mask, 0);
    }

    #[test]
    fn intel_hybrid_8p16e_isolates_pcore_primaries_and_routes_bg_to_siblings_and_ecores() {
        let nodes = topo_intel_hybrid_8p16e();
        let plan = solve_topology(&nodes, 0xFFFF_FFFF, 14, true, true).unwrap();
        assert!(!plan.is_single_domain);
        assert_eq!(plan.best_domain_mask, 0x0000_FFFF); // 8 P-cores
        assert_eq!(plan.lower_domain_mask, 0xFFFF_0000); // 16 E-cores
        assert_eq!(plan.d3dbg_lp, Some(31)); // Last E-core LP31
        assert_eq!(plan.critical_mask, 0x0000_5554); // 7 shielded P-core primaries
        assert_eq!(plan.background_mask, 0x7FFF_AAAA); // 8 P-siblings + 15 E-cores (LP 16..30)
    }

    #[test]
    fn non_smt_single_ccd_gracefully_falls_back_while_keeping_dpc_shield() {
        // 8C/8T (SMT disabled in BIOS on 8C/16T)
        let nodes: Vec<CpuSetNode> = (0u8..8)
            .map(|lp| CpuSetNode {
                id: 0x100 + u32::from(lp),
                group: 0,
                lp,
                core_index: lp,
                llc_index: 0,
                efficiency_class: 0,
                l3_bytes: 96 * MIB,
            })
            .collect();
        let plan = solve_topology(&nodes, 0xFF, 14, true, true).unwrap();
        assert!(plan.dpc_shield_applied);
        assert!(!plan.smt_split_applied); // No SMT siblings and no lower cores -> clean fallback
        assert_eq!(plan.critical_mask, 0xFE); // LP 1..=7 (Core 0 LP0 shielded!)
        assert_eq!(plan.background_mask, 0);
    }
}
