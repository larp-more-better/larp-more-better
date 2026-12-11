use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_ROOT_SIGNATURE_FLAGS, D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS,
    D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS, D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS,
    D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS, D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS,
    D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS, D3D12_ROOT_SIGNATURE_FLAG_NONE,
};

const META: &str = "LARP_BUBBLE_SURGERY";

fn toggle_from(own: Option<&str>, meta: Option<&str>, in_meta: bool) -> bool {
    match own.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => in_meta && meta.map(str::trim) == Some("1"),
    }
}

fn toggle(cell: &OnceLock<bool>, var: &str, in_meta: bool) -> bool {
    *cell.get_or_init(|| {
        let own = std::env::var(var).ok();
        let meta = std::env::var(META).ok();
        let on = toggle_from(own.as_deref(), meta.as_deref(), in_meta);
        if on {
            tracing::info!("bubbles: {var} on");
        }
        on
    })
}

pub(crate) fn narrow_host_drains() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_NARROW_HOST_DRAINS", true)
}

pub(crate) fn fix_bound_split_render_res() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_FIX_BOUND_SPLIT_RENDER_RES", false)
}

pub(crate) fn rootsig_deny_unused() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_ROOTSIG_DENY_UNUSED", false)
}

pub(crate) fn unused_stage_denials(
    on: bool,
    compute: bool,
    mesh: bool,
    rects: bool,
    mesh_capable: bool,
) -> D3D12_ROOT_SIGNATURE_FLAGS {
    if !on || compute {
        return D3D12_ROOT_SIGNATURE_FLAG_NONE;
    }
    let mut deny =
        D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS;
    if !rects {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS;
    }
    if mesh {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS;
    }
    if mesh_capable {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;
        if !mesh {
            deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS;
        }
    }
    deny
}

pub(crate) fn absorb_barrier_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_ABSORB_BARRIER_LISTS", true)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    Full,
    Lead { empty: bool },
    Plain,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SyncPlan {
    pub(crate) keep: Vec<bool>,
    pub(crate) full_before: Vec<bool>,
}

pub(crate) fn plan_syncs(slots: &[Slot], starts: &[usize], absorb: bool) -> SyncPlan {
    let n = slots.len();
    let mut keep = vec![true; n];
    let mut full_before = vec![false; n];
    let mut fresh = true;
    for (i, slot) in slots.iter().enumerate() {
        if starts.contains(&i) {
            fresh = true;
        }
        let ends_group = i + 1 == n || starts.contains(&(i + 1));
        match *slot {
            Slot::Full if absorb && (fresh || ends_group) => keep[i] = false,
            Slot::Full => fresh = true,
            Slot::Lead { empty } => {
                full_before[i] = !fresh;
                fresh = empty;
            }
            Slot::Plain => fresh = false,
        }
    }
    SyncPlan { keep, full_before }
}

pub(crate) fn moved_start(plan: &SyncPlan, start: usize) -> usize {
    (0..start.min(plan.keep.len())).map(|i| usize::from(plan.keep[i]) + usize::from(plan.full_before[i])).sum::<usize>()
        + start.saturating_sub(plan.keep.len())
}

pub(crate) fn barrier_skip_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    toggle(&ON, "LARP_BARRIER_SKIP_READS", false)
}

const READ_ACCESS: u32 = 0x1 | 0x2 | 0x4 | 0x40 | 0x80 | 0x200 | 0x800 | 0x2000 | 0x4000 | 0x10000;

pub(crate) fn reads_only(sync: [u32; 2], access: [u32; 2]) -> bool {
    access.iter().all(|&a| a != 0 && a & !READ_ACCESS == 0)
        && sync[1] & !sync[0] == 0
        && access[1] & !access[0] == 0
}

pub(crate) fn texture_reads_only(sync: [u32; 2], access: [u32; 2], layout: [u32; 2], flags: u32) -> bool {
    layout[0] == layout[1] && flags == 0 && reads_only(sync, access)
}

pub(crate) trait LeadSync {
    fn lead_sync(&self) -> &AtomicBool;
    fn has_barrier(&self) -> &AtomicBool;
}

impl LeadSync for crate::host::HostList {
    fn lead_sync(&self) -> &AtomicBool {
        &self.lead_sync
    }

    fn has_barrier(&self) -> &AtomicBool {
        &self.has_barrier
    }
}

pub(crate) fn swap_untouched<H: LeadSync>(slot: &mut Option<H>, fresh: H, narrow: bool) -> Option<H> {
    let owed = narrow
        && slot.as_ref().is_some_and(|done| done.lead_sync().load(Relaxed) || done.has_barrier().load(Relaxed));
    let done = slot.replace(fresh);
    if owed && let Some(now) = slot.as_ref() {
        now.lead_sync().store(true, Relaxed);
    }
    done
}

pub(crate) fn instance_drain(narrow: bool, drained: bool, written: &[(u64, u64)], at: u64, len: u64) -> bool {
    !narrow || !drained || written.iter().any(|&(a, l)| at < a.saturating_add(l) && a < at.saturating_add(len))
}

pub(crate) fn builds_drain(narrow: bool, instances_drained: bool) -> bool {
    !(narrow && instances_drained)
}

pub(crate) fn sizes_drain(narrow: bool, copied: bool) -> bool {
    !narrow || copied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_value_wins_over_meta() {
        assert!(toggle_from(Some("1"), None, false));
        assert!(toggle_from(Some(" 1 "), Some("0"), true));
        assert!(!toggle_from(Some("0"), Some("1"), true));
        assert!(!toggle_from(None, None, true));
        assert!(!toggle_from(Some("yes"), None, true));
    }

    #[test]
    fn meta_turns_on_only_stackable_strikes() {
        assert!(toggle_from(None, Some("1"), true));
        assert!(!toggle_from(None, Some("1"), false));
        assert!(!toggle_from(None, Some("0"), true));
    }

    use Slot::{Full, Lead, Plain};

    #[test]
    fn lead_at_group_start_needs_no_full() {
        let plan = plan_syncs(&[Lead { empty: false }, Plain], &[0], false);
        assert_eq!(plan.full_before, vec![false, false]);
        assert_eq!(plan.keep, vec![true, true]);
    }

    #[test]
    fn lead_behind_work_gets_its_full_back() {
        let plan = plan_syncs(&[Plain, Lead { empty: false }], &[0], false);
        assert_eq!(plan.full_before, vec![false, true]);
    }

    #[test]
    fn lead_behind_work_across_a_group_start_needs_none() {
        let plan = plan_syncs(&[Plain, Lead { empty: false }], &[0, 1], false);
        assert_eq!(plan.full_before, vec![false, false]);
    }

    #[test]
    fn empty_sync_only_lists_collapse_to_one_full() {
        let plan = plan_syncs(&[Plain, Lead { empty: true }, Lead { empty: true }, Lead { empty: false }, Plain], &[0], false);
        assert_eq!(plan.full_before, vec![false, true, false, false, false]);
    }

    #[test]
    fn lead_with_work_keeps_the_next_lead_full() {
        let plan = plan_syncs(&[Plain, Lead { empty: false }, Lead { empty: false }], &[0], false);
        assert_eq!(plan.full_before, vec![false, true, true]);
    }

    #[test]
    fn repeat_full_kept_without_absorb() {
        let plan = plan_syncs(&[Full, Plain, Full, Full], &[0], false);
        assert_eq!(plan.keep, vec![true; 4]);
        assert_eq!(plan.full_before, vec![false; 4]);
    }

    #[test]
    fn repeat_full_dropped_at_group_edges_and_behind_another_full() {
        let plan = plan_syncs(&[Full, Plain, Full, Full, Plain, Full], &[0], true);
        assert_eq!(plan.keep, vec![false, true, true, false, true, false]);
    }

    #[test]
    fn repeat_full_between_work_is_kept() {
        let plan = plan_syncs(&[Plain, Full, Plain], &[0], true);
        assert_eq!(plan.keep, vec![true, true, true]);
    }

    #[test]
    fn kept_repeat_full_serves_a_following_lead() {
        let plan = plan_syncs(&[Plain, Full, Lead { empty: false }], &[0], true);
        assert_eq!(plan.keep, vec![true, true, true]);
        assert_eq!(plan.full_before, vec![false, false, false]);
    }

    #[test]
    fn dropped_repeat_full_at_a_group_start_still_leaves_the_group_fresh() {
        let plan = plan_syncs(&[Plain, Full, Lead { empty: false }], &[0, 1], true);
        assert_eq!(plan.keep, vec![true, false, true]);
        assert_eq!(plan.full_before, vec![false, false, false]);
    }

    #[test]
    fn starts_move_with_drops_and_inserts() {
        let plan = plan_syncs(&[Plain, Full, Full, Plain, Lead { empty: false }, Plain], &[0, 3], true);
        assert_eq!(plan.keep, vec![true, true, false, true, true, true]);
        assert_eq!(plan.full_before, vec![false, false, false, false, true, false]);
        assert_eq!(moved_start(&plan, 0), 0);
        assert_eq!(moved_start(&plan, 3), 2);
        assert_eq!(moved_start(&plan, 4), 3);
        assert_eq!(moved_start(&plan, 5), 5);
        assert_eq!(moved_start(&plan, 6), 6);
    }

    const PIXEL: u32 = 0x10;
    const COMPUTE: u32 = 0x80;
    const COPY: u32 = 0x200;
    const SRV: u32 = 0x80;
    const COPY_SOURCE: u32 = 0x800;

    #[test]
    fn read_to_read_is_skippable() {
        assert!(reads_only([PIXEL, PIXEL], [SRV, SRV]));
        assert!(reads_only([PIXEL | COMPUTE, PIXEL], [SRV | 0x200, SRV]));
        assert!(reads_only([PIXEL | COMPUTE, COMPUTE], [0x40 | SRV, 0x40]));
    }

    #[test]
    fn any_write_or_common_side_is_kept() {
        let s = [PIXEL, PIXEL];
        assert!(!reads_only(s, [0x10, 0x80]));
        assert!(!reads_only(s, [0x80, 0x10]));
        assert!(!reads_only(s, [0x80, 0x400]));
        assert!(!reads_only(s, [0x20, 0x40]));
        assert!(!reads_only(s, [0x8000, 0x4000]));
        assert!(!reads_only(s, [0, 0x80]));
        assert!(!reads_only(s, [0x80, 0]));
        assert!(!reads_only(s, [0x8000_0000, 0x80]));
        assert!(!reads_only(s, [0x10 | 0x80, 0x80]));
        assert!(!reads_only(s, [0x8000_0000 | 0x80, 0x80]));
    }

    #[test]
    fn read_to_read_that_widens_sync_or_access_is_kept() {
        assert!(!reads_only([COMPUTE, PIXEL], [SRV, SRV]));
        assert!(!reads_only([PIXEL, COPY], [SRV, COPY_SOURCE]));
        assert!(!reads_only([PIXEL, PIXEL], [SRV, COPY_SOURCE]));
        assert!(!reads_only([PIXEL, PIXEL | COPY], [SRV, SRV]));
        assert!(!reads_only([PIXEL, PIXEL], [SRV, SRV | COPY_SOURCE]));
        assert!(!reads_only([0x1, PIXEL], [SRV, SRV]));
        assert!(!texture_reads_only([COMPUTE, PIXEL], [SRV, SRV], [5, 5], 0));
        assert!(!texture_reads_only([PIXEL, PIXEL], [SRV, COPY_SOURCE], [5, 5], 0));
    }

    #[test]
    fn texture_read_to_read_needs_the_same_layout_and_no_discard() {
        let s = [PIXEL, PIXEL];
        assert!(texture_reads_only(s, [0x80, 0x80], [5, 5], 0));
        assert!(texture_reads_only([PIXEL | COPY, COPY], [SRV | COPY_SOURCE, COPY_SOURCE], [5, 5], 0));
        assert!(!texture_reads_only(s, [0x80, 0x80], [5, 6], 0));
        assert!(!texture_reads_only(s, [0x80, 0x80], [5, 5], 1));
        assert!(!texture_reads_only(s, [0x10, 0x80], [5, 5], 0));
    }

    #[derive(Default)]
    struct Fake {
        lead: AtomicBool,
        barrier: AtomicBool,
    }

    impl LeadSync for Fake {
        fn lead_sync(&self) -> &AtomicBool {
            &self.lead
        }

        fn has_barrier(&self) -> &AtomicBool {
            &self.barrier
        }
    }

    fn promoted(lead: bool, barrier: bool, narrow: bool) -> (bool, bool) {
        let done = Fake::default();
        done.lead.store(lead, Relaxed);
        done.barrier.store(barrier, Relaxed);
        let mut slot = Some(done);
        let old = swap_untouched(&mut slot, Fake::default(), narrow).expect("the released list");
        (old.lead.load(Relaxed), slot.expect("the replacement").lead.load(Relaxed))
    }

    #[test]
    fn untouched_promotion_keeps_the_deferred_lead_sync() {
        assert!(promoted(true, false, true).1);
    }

    #[test]
    fn untouched_promotion_owes_a_full_for_dropped_barriers() {
        assert!(promoted(false, true, true).1);
        assert!(promoted(true, true, true).1);
    }

    #[test]
    fn untouched_promotion_owes_nothing_for_a_bare_list_or_when_off() {
        assert!(!promoted(false, false, true).1);
        assert!(!promoted(false, true, false).1);
    }

    #[test]
    fn untouched_promotion_of_an_empty_slot_owes_nothing() {
        let mut slot: Option<Fake> = None;
        assert!(swap_untouched(&mut slot, Fake::default(), true).is_none());
        assert!(!slot.expect("the replacement").lead.load(Relaxed));
    }

    #[test]
    fn denials_off_or_compute_leave_the_root_as_is() {
        assert_eq!(unused_stage_denials(false, false, true, false, true), D3D12_ROOT_SIGNATURE_FLAG_NONE);
        assert_eq!(unused_stage_denials(true, true, false, false, true), D3D12_ROOT_SIGNATURE_FLAG_NONE);
    }

    #[test]
    fn vertex_pipeline_denies_every_stage_it_lacks() {
        let deny = unused_stage_denials(true, false, false, false, true);
        assert_eq!(
            deny,
            D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
                | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
                | D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS
                | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS
                | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
        );
        assert!(!deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS));
    }

    #[test]
    fn mesh_pipeline_keeps_mesh_and_denies_vertex() {
        let deny = unused_stage_denials(true, false, true, false, true);
        assert!(deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS));
        assert!(!deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS));
    }

    #[test]
    fn rectangle_pipeline_keeps_its_geometry_stage() {
        let deny = unused_stage_denials(true, false, false, true, true);
        assert!(!deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS));
        assert!(deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS));
    }

    #[test]
    fn mesh_flags_only_on_mesh_capable_hosts() {
        let deny = unused_stage_denials(true, false, false, false, false);
        assert!(!deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS));
        assert!(!deny.contains(D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS));
    }

    #[test]
    fn instance_drain_kept_when_off() {
        assert!(instance_drain(false, true, &[], 0, 16));
    }

    #[test]
    fn first_instance_pass_drains_title_work() {
        assert!(instance_drain(true, false, &[], 0, 16));
    }

    #[test]
    fn later_instance_pass_on_a_fresh_array_skips_the_drain() {
        assert!(!instance_drain(true, true, &[(0, 16), (64, 32)], 16, 48));
    }

    #[test]
    fn later_instance_pass_rewriting_an_array_drains() {
        assert!(instance_drain(true, true, &[(0, 16), (64, 32)], 80, 4));
        assert!(instance_drain(true, true, &[(64, 32)], 60, 8));
        assert!(instance_drain(true, true, &[(64, 32)], 64, 32));
    }

    #[test]
    fn builds_drain_skipped_only_behind_the_instance_drain() {
        assert!(builds_drain(false, true));
        assert!(builds_drain(true, false));
        assert!(!builds_drain(true, true));
    }

    #[test]
    fn sizes_drain_kept_behind_a_copy() {
        assert!(sizes_drain(false, false));
        assert!(sizes_drain(true, true));
        assert!(!sizes_drain(true, false));
    }
}
