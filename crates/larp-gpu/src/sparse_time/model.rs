use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

/// Max selectors in the per-PSO bit mask.
pub(super) const TARGETS: usize = u16::BITS as usize;
pub(super) const DEFAULT_TOP_STRIDE: u64 = 15;
const MAX_TOP_N: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Targets(Vec<String>);

impl Targets {
    pub(super) fn parse(spec: &str) -> Result<Self, &'static str> {
        if spec.trim().is_empty() {
            return Ok(Self(Vec::new()));
        }
        let mut seen = BTreeSet::new();
        for value in spec.split(',') {
            let value = value.trim();
            let hex = value
                .strip_prefix("0x")
                .or_else(|| value.strip_prefix("0X"))
                .unwrap_or(value);
            if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err("expected comma-separated 1–16 digit hexadecimal shader hashes");
            }
            seen.insert(hex.to_ascii_lowercase());
        }
        if seen.len() > TARGETS {
            return Err("at most 16 distinct shader selectors are supported");
        }
        Ok(Self(seen.into_iter().collect()))
    }

    pub(super) fn names(&self) -> &[String] {
        &self.0
    }

    pub(super) fn mask<'a>(&self, hashes: impl IntoIterator<Item = &'a str>) -> u16 {
        let mut mask = 0;
        for hash in hashes {
            for (index, prefix) in self.0.iter().enumerate() {
                if hash
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
                {
                    mask |= 1 << index;
                }
            }
        }
        mask
    }
}

/// Parses `LARP_TIME_TOP` (`0` = OFF) and `LARP_TIME_TOP_STRIDE` (default `15`).
pub(super) fn parse_top_config(top_raw: Option<&str>, stride_raw: Option<&str>) -> (usize, u64) {
    let top_n = top_raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<usize>().ok())
        .map_or(0, |n| n.min(MAX_TOP_N));
    let stride = stride_raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(DEFAULT_TOP_STRIDE, |s| s.max(1));
    (top_n, stride)
}

/// Operation category for `LARP_TIME_PHASES=1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum OpCat {
    Draw = 0,
    DrawIndexed = 1,
    ExecuteIndirect = 2,
    Dispatch = 3,
    DispatchMesh = 4,
    Copy = 5,
    Clear = 6,
    BvhBuild = 7,
    Dlss = 8,
    Barrier = 9,
}

impl OpCat {
    pub(super) const COUNT: usize = 10;

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Draw => "Draw",
            Self::DrawIndexed => "DrawIndexed",
            Self::ExecuteIndirect => "ExecuteIndirect",
            Self::Dispatch => "Dispatch",
            Self::DispatchMesh => "DispatchMesh",
            Self::Copy => "Copy",
            Self::Clear => "Clear",
            Self::BvhBuild => "BVH_Build",
            Self::Dlss => "DLSS",
            Self::Barrier => "Barrier",
        }
    }

    const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Draw,
            1 => Self::DrawIndexed,
            2 => Self::ExecuteIndirect,
            3 => Self::Dispatch,
            4 => Self::DispatchMesh,
            5 => Self::Copy,
            6 => Self::Clear,
            7 => Self::BvhBuild,
            8 => Self::Dlss,
            _ => Self::Barrier,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct PhaseKey {
    pub(super) id: Option<u32>,
    pub(super) name: Option<&'static str>,
}

impl PhaseKey {
    pub(super) fn label(self) -> Cow<'static, str> {
        match self.id {
            None => Cow::Borrowed("phase_unscoped"),
            Some(id) => {
                if let Some(raw) = self.name
                    && let Some((_, short)) = raw.split_once(": ")
                {
                    Cow::Owned(format!("phase_{id} ({short})"))
                } else {
                    Cow::Owned(format!("phase_{id}"))
                }
            }
        }
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct PhaseBucket {
    pub(super) us: f64,
    pub(super) calls: u64,
    pub(super) draws: u64,
}

impl PhaseBucket {
    fn add(&mut self, us: f64, calls: u64, draws: u64) {
        self.us += us;
        self.calls += calls;
        self.draws += draws;
    }

    fn merge(&mut self, other: &Self) {
        self.add(other.us, other.calls, other.draws);
    }
}

#[derive(Default, Clone)]
pub(super) struct PhaseStats {
    pub(super) phases: BTreeMap<PhaseKey, PhaseBucket>,
    pub(super) ops: [PhaseBucket; OpCat::COUNT],
    pub(super) phase_ops: BTreeMap<(PhaseKey, OpCat), PhaseBucket>,
    pub(super) overflow_drops: u64,
}

impl PhaseStats {
    pub(super) fn record(
        &mut self,
        key: PhaseKey,
        op: OpCat,
        us: f64,
        calls: u64,
        draws: u64,
    ) {
        self.phases.entry(key).or_default().add(us, calls, draws);
        self.ops[op as usize].add(us, calls, draws);
        self.phase_ops
            .entry((key, op))
            .or_default()
            .add(us, calls, draws);
    }

    pub(super) fn merge(&mut self, other: &Self) {
        for (&key, bucket) in &other.phases {
            self.phases.entry(key).or_default().merge(bucket);
        }
        for (dst, src) in self.ops.iter_mut().zip(&other.ops) {
            dst.merge(src);
        }
        for (&key, bucket) in &other.phase_ops {
            self.phase_ops.entry(key).or_default().merge(bucket);
        }
        self.overflow_drops += other.overflow_drops;
    }

    fn write_bucket_map<'a>(
        out: &mut String,
        mut items: Vec<(Cow<'a, str>, &PhaseBucket)>,
        frames: f64,
    ) {
        items.sort_unstable_by(|a, b| b.1.us.total_cmp(&a.1.us));
        out.push('{');
        for (i, (label, bucket)) in items.into_iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let escaped = label.replace('\\', "\\\\").replace('"', "\\\"");
            let _ = write!(
                out,
                "\"{escaped}\":{{\"ms_per_frame\":{:.4},\"calls_per_frame\":{:.3},\"draws_per_frame\":{:.3}}}",
                bucket.us / (1_000.0 * frames),
                bucket.calls as f64 / frames,
                bucket.draws as f64 / frames,
            );
        }
        out.push('}');
    }

    pub(super) fn write_json_fields(&self, out: &mut String, frames: u64) {
        let frames_f = frames.max(1) as f64;
        let _ = write!(out, ",\"gpu_phase_overflow_drops\":{},\"gpu_phases\":", self.overflow_drops);
        let phase_items: Vec<(Cow<'_, str>, &PhaseBucket)> = self
            .phases
            .iter()
            .map(|(k, b)| (k.label(), b))
            .collect();
        Self::write_bucket_map(out, phase_items, frames_f);

        out.push_str(",\"gpu_ops\":");
        let op_items: Vec<(Cow<'_, str>, &PhaseBucket)> = self
            .ops
            .iter()
            .enumerate()
            .filter(|(_, b)| b.calls > 0)
            .map(|(i, b)| (Cow::Borrowed(OpCat::from_index(i).as_str()), b))
            .collect();
        Self::write_bucket_map(out, op_items, frames_f);

        out.push_str(",\"gpu_phase_ops\":");
        let phase_op_items: Vec<(Cow<'_, str>, &PhaseBucket)> = self
            .phase_ops
            .iter()
            .map(|((k, op), b)| (Cow::Owned(format!("{}/{}", k.label(), op.as_str())), b))
            .collect();
        Self::write_bucket_map(out, phase_op_items, frames_f);
    }

    pub(super) fn top_phases(&self, frames: u64, limit: usize) -> Vec<(String, f64, f64, f64)> {
        let frames_f = frames.max(1) as f64;
        let mut items: Vec<_> = self
            .phases
            .iter()
            .map(|(k, b)| {
                (
                    k.label().into_owned(),
                    b.us / (1_000.0 * frames_f),
                    b.calls as f64 / frames_f,
                    b.draws as f64 / frames_f,
                )
            })
            .collect();
        items.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        items.truncate(limit);
        items
    }

    pub(super) fn top_ops(&self, frames: u64) -> Vec<(&'static str, f64, f64, f64)> {
        let frames_f = frames.max(1) as f64;
        let mut items: Vec<_> = self
            .ops
            .iter()
            .enumerate()
            .filter(|(_, b)| b.calls > 0)
            .map(|(i, b)| {
                (
                    OpCat::from_index(i).as_str(),
                    b.us / (1_000.0 * frames_f),
                    b.calls as f64 / frames_f,
                    b.draws as f64 / frames_f,
                )
            })
            .collect();
        items.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        items
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TopShaderMeta {
    pub(super) stage: &'static str,
    pub(super) hash: String,
    pub(super) replaced: bool,
    pub(super) key: String,
}

impl TopShaderMeta {
    #[cfg(test)]
    pub(super) fn new(stage_name: &str, hash: &str, replaced: bool) -> Self {
        Self::with_short_stage(short_stage(stage_name), hash, replaced)
    }

    pub(super) fn with_short_stage(stage: &'static str, hash: &str, replaced: bool) -> Self {
        let key = format!("{stage}:{hash}");
        Self {
            stage,
            hash: hash.to_owned(),
            replaced,
            key,
        }
    }
}

pub(super) fn short_stage(stage: &str) -> &'static str {
    match stage {
        "compute" => "CS",
        "vertex" => "VS",
        "pixel" => "PS",
        "mesh" => "MS",
        "amplification" => "AS",
        "geometry" => "GS",
        "hull" => "HS",
        "domain" => "DS",
        _ => "SH",
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct TopShaderBucket {
    pub(super) us: f64,
    pub(super) calls: u64,
    pub(super) phase_us: BTreeMap<Option<u32>, f64>,
}

impl TopShaderBucket {
    pub(super) fn dominant_phase(&self) -> Option<u32> {
        self.phase_us
            .iter()
            .max_by(|(p_a, u_a), (p_b, u_b)| {
                u_a.total_cmp(u_b).then_with(|| match (p_a, p_b) {
                    (Some(a), Some(b)) => b.cmp(a),
                    (Some(_), None) => std::cmp::Ordering::Greater,
                    (None, Some(_)) => std::cmp::Ordering::Less,
                    (None, None) => std::cmp::Ordering::Equal,
                })
            })
            .and_then(|(&phase, _)| phase)
    }
}

#[derive(Default, Clone)]
pub(super) struct TopStats {
    pub(super) shaders: HashMap<u32, TopShaderBucket>,
    pub(super) total_us: f64,
    pub(super) sampled_frames: u64,
    pub(super) overflow_drops: u64,
}

impl TopStats {
    pub(super) fn record(&mut self, shader_ids: &[u32], phase_id: Option<u32>, us: f64) {
        self.total_us += us;
        for &id in shader_ids {
            let entry = self.shaders.entry(id).or_default();
            entry.us += us;
            entry.calls += 1;
            *entry.phase_us.entry(phase_id).or_insert(0.0) += us;
        }
    }

    pub(super) fn merge(&mut self, other: &Self) {
        self.total_us += other.total_us;
        self.sampled_frames += other.sampled_frames;
        self.overflow_drops += other.overflow_drops;
        for (&id, bucket) in &other.shaders {
            let dst = self.shaders.entry(id).or_default();
            dst.us += bucket.us;
            dst.calls += bucket.calls;
            for (&phase, &pus) in &bucket.phase_us {
                *dst.phase_us.entry(phase).or_insert(0.0) += pus;
            }
        }
    }

    pub(super) fn ranked<'a>(
        &self,
        top_n: usize,
        catalog: &'a [TopShaderMeta],
    ) -> Vec<(&'a TopShaderMeta, f64, f64, f64, Option<u32>)> {
        let denom = self.sampled_frames.max(1) as f64;
        let mut items: Vec<_> = self
            .shaders
            .iter()
            .filter_map(|(&id, bucket)| {
                let meta = catalog.get(id as usize)?;
                let ms_per_frame = bucket.us / (1_000.0 * denom);
                let calls_per_frame = bucket.calls as f64 / denom;
                let mean_us = if bucket.calls > 0 {
                    bucket.us / bucket.calls as f64
                } else {
                    0.0
                };
                Some((meta, ms_per_frame, calls_per_frame, mean_us, bucket.dominant_phase()))
            })
            .collect();
        items.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        items.truncate(top_n);
        items
    }

    pub(super) fn write_json_fields(&self, out: &mut String, top_n: usize, catalog: &[TopShaderMeta]) {
        let denom = self.sampled_frames.max(1) as f64;
        let total_ms = self.total_us / (1_000.0 * denom);
        let _ = write!(
            out,
            ",\"sampled_frames\":{},\"gpu_top_total_ms\":{total_ms:.4},\"gpu_top_overflow_drops\":{},\"gpu_top_shaders\":{{",
            self.sampled_frames, self.overflow_drops
        );
        for (i, (meta, ms_per_frame, calls_per_frame, mean_us, dominant_phase)) in
            self.ranked(top_n, catalog).into_iter().enumerate()
        {
            if i > 0 {
                out.push(',');
            }
            let phase_json = match dominant_phase {
                Some(id) => id.to_string(),
                None => "null".to_owned(),
            };
            let _ = write!(
                out,
                "\"{}\":{{\"stage\":\"{}\",\"hash\":\"{}\",\"replaced\":{},\"phase_id\":{phase_json},\"ms_per_frame\":{ms_per_frame:.4},\"calls_per_frame\":{calls_per_frame:.3},\"mean_us\":{mean_us:.3}}}",
                meta.key, meta.stage, meta.hash, meta.replaced
            );
        }
        out.push('}');
    }
}

/// Each readback slice is written once per resolve flight and reusable only
/// after its exact queue fence has passed and the CPU consumed the slice.
pub(super) struct FenceRing<const N: usize> {
    last: [u64; N],
    next: usize,
}

impl<const N: usize> FenceRing<N> {
    pub(super) fn new() -> Self {
        Self {
            last: [0; N],
            next: 0,
        }
    }

    pub(super) fn vacant(&self) -> Option<usize> {
        (0..N)
            .map(|step| (self.next + step) % N)
            .find(|&slot| self.last[slot] == 0)
    }

    pub(super) fn sent(&mut self, slot: usize, fence: u64) {
        assert_eq!(self.last[slot], 0);
        assert_ne!(fence, 0);
        self.last[slot] = fence;
        self.next = (slot + 1) % N;
    }

    pub(super) fn readable(&self, slot: usize, done: u64) -> bool {
        // D3D12 returns UINT64_MAX when the device has been removed.
        self.last[slot] != 0 && done != u64::MAX && self.last[slot] <= done
    }

    pub(super) fn consumed(&mut self, slot: usize) {
        self.last[slot] = 0;
    }
}

pub(super) fn percentile_index(len: usize, percentile: usize) -> usize {
    (len * percentile).div_ceil(100).saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_selectors_are_case_insensitive_and_preserve_leading_zeroes() {
        let targets = Targets::parse(" 0x037ba4fa ,037ba4fa, 001020304050607F,0XFa ").unwrap();
        assert_eq!(targets.names(), ["001020304050607f", "037ba4fa", "fa"]);
        assert_eq!(
            targets.mask(["037ba4FA12345678", "FA123456789ABCDE"]),
            0b110
        );
        assert_eq!(
            targets.mask(["001020304050607e", "37ba4fa012345678", "001020304050607"]),
            0
        );
        assert_eq!(targets.mask(["001020304050607F", "001020304050607f"]), 1);
    }

    #[test]
    fn malformed_selectors_fail_as_a_set() {
        for spec in [
            "1,",
            "0x",
            "0123456789abcdef0",
            "abc,,def",
            "g12",
            "-1",
            "1 2",
        ] {
            assert!(Targets::parse(spec).is_err(), "{spec}");
        }
        assert!(Targets::parse("0,1,2,3,4,5,6,7,8,9,a,b,c,d,e,f,10").is_err());
    }

    #[test]
    fn default_off_never_matches_any_pipeline() {
        let targets = Targets::parse(" \t").unwrap();
        assert!(targets.names().is_empty());
        assert_eq!(targets.mask(["037ba4fa00000000", "abcdef0123456789"]), 0);
    }

    #[test]
    fn flight_slots_wrap_only_after_fence_and_consumption() {
        let mut ring = FenceRing::<2>::new();
        assert_eq!(ring.vacant(), Some(0));
        ring.sent(0, 10);
        assert_eq!(ring.vacant(), Some(1));
        ring.sent(1, 12);
        assert_eq!(ring.vacant(), None);
        assert!(!ring.readable(0, 9));
        assert!(!ring.readable(0, u64::MAX));
        assert!(ring.readable(0, 10));
        assert!(!ring.readable(1, 10));
        assert_eq!(ring.vacant(), None);
        ring.consumed(0);
        assert!(!ring.readable(0, 12));
        assert_eq!(ring.vacant(), Some(0));
        ring.sent(0, 15);
        assert!(!ring.readable(0, 12));
        assert!(ring.readable(1, 12));
        ring.consumed(1);
        assert_eq!(ring.vacant(), Some(1));
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        assert_eq!(percentile_index(1, 95), 0);
        assert_eq!(percentile_index(20, 95), 18);
        assert_eq!(percentile_index(20, 50), 9);
    }

    #[test]
    fn top_config_defaults_and_clamps() {
        assert_eq!(parse_top_config(None, None), (0, 15));
        assert_eq!(parse_top_config(Some("0"), Some("0")), (0, 1));
        assert_eq!(parse_top_config(Some("32"), None), (32, 15));
        assert_eq!(parse_top_config(Some("5000"), Some("8")), (MAX_TOP_N, 8));
        assert_eq!(parse_top_config(Some("bad"), Some("bad")), (0, 15));
    }

    #[test]
    fn phase_stats_aggregates_and_sorts_descending() {
        let mut stats = PhaseStats::default();
        let p21 = PhaseKey { id: Some(21), name: Some("phase 21: paraboloid shadows") };
        let p46 = PhaseKey { id: Some(46), name: Some("phase 46: ray-traced local shadows") };
        let p28 = PhaseKey { id: Some(28), name: None };
        let none = PhaseKey { id: None, name: None };
        assert_eq!(p21.label(), "phase_21 (paraboloid shadows)");
        assert_eq!(p28.label(), "phase_28");
        assert_eq!(none.label(), "phase_unscoped");

        stats.record(p21, OpCat::DrawIndexed, 4_000.0, 200, 200);
        stats.record(p21, OpCat::Barrier, 500.0, 20, 0);
        stats.record(p46, OpCat::Dispatch, 8_000.0, 4, 0);
        stats.record(p28, OpCat::ExecuteIndirect, 1_500.0, 10, 10);
        stats.overflow_drops = 3;

        let mut json = String::new();
        stats.write_json_fields(&mut json, 2);
        let idx46 = json.find("\"phase_46 (ray-traced local shadows)\"").unwrap();
        let idx21 = json.find("\"phase_21 (paraboloid shadows)\"").unwrap();
        let idx28 = json.find("\"phase_28\"").unwrap();
        assert!(idx46 < idx21 && idx21 < idx28, "{json}");
        assert!(json.contains("\"gpu_phase_overflow_drops\":3"), "{json}");
        assert!(json.contains("\"Dispatch\":{\"ms_per_frame\":4.0000,\"calls_per_frame\":2.000,\"draws_per_frame\":0.000}"), "{json}");
        assert!(json.contains("\"DrawIndexed\":{\"ms_per_frame\":2.0000,\"calls_per_frame\":100.000,\"draws_per_frame\":100.000}"), "{json}");
    }

    #[test]
    fn top_stats_ranks_top_n_without_double_counting_total_ms() {
        let catalog = vec![
            TopShaderMeta::new("compute", "6d7fe7745ab9c6d8", true),
            TopShaderMeta::new("mesh", "aaaa1111bbbb2222", false),
            TopShaderMeta::new("pixel", "cccc3333dddd4444", false),
            TopShaderMeta::new("compute", "eeee5555ffff6666", false),
        ];
        let mut stats = TopStats { sampled_frames: 2, ..Default::default() };
        stats.record(&[0], Some(11), 6_000.0);
        stats.record(&[0], Some(36), 1_000.0);
        stats.record(&[1, 2], Some(1), 4_000.0);
        stats.record(&[3], None, 1_000.0);
        let mut json = String::new();
        stats.write_json_fields(&mut json, 3, &catalog);
        assert!(json.contains("\"sampled_frames\":2"), "{json}");
        assert!(json.contains("\"gpu_top_total_ms\":6.0000"), "{json}");
        assert!(json.contains("\"CS:6d7fe7745ab9c6d8\":{\"stage\":\"CS\",\"hash\":\"6d7fe7745ab9c6d8\",\"replaced\":true,\"phase_id\":11,\"ms_per_frame\":3.5000,\"calls_per_frame\":1.000,\"mean_us\":3500.000}"), "{json}");
        assert!(json.contains("\"MS:aaaa1111bbbb2222\":{\"stage\":\"MS\",\"hash\":\"aaaa1111bbbb2222\",\"replaced\":false,\"phase_id\":1,"), "{json}");
        assert!(json.contains("\"PS:cccc3333dddd4444\""), "{json}");
        assert!(!json.contains("eeee5555ffff6666"), "top_n=3 should truncate 4th shader: {json}");
    }

    #[test]
    fn top_stats_separates_indirect_compute_from_direct_compute() {
        let catalog = vec![
            TopShaderMeta::new("compute", "aaaa1111bbbb2222", false),
            TopShaderMeta::with_short_stage("CS_IND", "aaaa1111bbbb2222", false),
        ];
        let mut stats = TopStats { sampled_frames: 1, ..Default::default() };
        stats.record(&[0], Some(11), 1_000.0);
        stats.record(&[1], None, 2_500.0);
        let mut json = String::new();
        stats.write_json_fields(&mut json, 4, &catalog);
        assert!(json.contains("\"CS:aaaa1111bbbb2222\""), "{json}");
        assert!(json.contains("\"CS_IND:aaaa1111bbbb2222\""), "{json}");
        assert!(json.contains("\"stage\":\"CS_IND\""), "{json}");
        assert!(json.contains("\"phase_id\":11"), "{json}");
        assert!(json.contains("\"phase_id\":null"), "{json}");
    }
}
