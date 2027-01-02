// SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from diesel/Cobalt a47d90d, render/room_light.rs, for LMB's PC packet emitter.
//! Only the room brightness in entry 50 is stabilized. A snapshot
//! belongs to one list, on either its records pages or its card constants buffer.

use super::*;
use larp_shader_abi::pc::{PcResourceAccess, PcStage};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
mod backing;
mod card;
mod night;
mod policy;
mod room;
use policy::ENTRIES;

// The first successful binding belongs to this command list. A redirected
// draw can revisit a previous viewport or descriptor. Preserve each version
// independently until NativeState::leave_list retires the pages. Head includes
// the descriptor and allocation generations, including dynamic ring slots.
struct Snapshot {
    head: Head,
    source: u64,
    viewport: [u32; 2],
    bytes: u32,
    stride: u32,
    span: Option<crate::shadow::FedSpan>,
    card: Option<card::Card>,
    gpu: u64,
}

#[derive(Default)]
pub(super) struct Cache {
    copies: [Vec<Snapshot>; 3],
    // Each live Point references its own (plan read, snapshot) per entry.
    // Box<Point> preserves the address while the packet is prepared.
    marks: Vec<(usize, [Option<(usize, usize)>; 3])>,
}

impl Cache {
    pub(super) fn clear(&mut self) {
        self.marks.clear();
        for copies in &mut self.copies {
            copies.clear();
        }
    }
}

static COPIES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static REUSES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static SKIPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn enabled() -> bool {
    static ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ACTIVE.get_or_init(|| {
        let active = std::env::var("LARP_GLOW_COPY").as_deref() == Ok("1");
        if active {
            tracing::info!(
                "glow copy: enabled for pixel table 0 entries 50, 41, 55 (window stabilization)"
            );
        }
        active
    })
}

fn note(i: usize, event: &'static str, bytes: u32) {
    let counter = match event {
        "copied" => &COPIES[i],
        "reused" => &REUSES[i],
        _ => &SKIPS[i],
    };
    if (counter.fetch_add(1, Relaxed) + 1).is_power_of_two() {
        tracing::info!(
            entry = ENTRIES[i],
            event,
            bytes,
            copies = COPIES[i].load(Relaxed),
            reused = REUSES[i].load(Relaxed),
            skipped = SKIPS[i].load(Relaxed),
            "glow copy: pixel constants"
        );
    }
}

fn pixel_read(meta: &PcPassPipelineMeta, entry: u32) -> Option<usize> {
    let plan = &meta.plan;
    let read = plan
        .reads
        .binary_search_by_key(&(0, entry), |r| (r.table_slot, r.entry))
        .ok()?;
    let ps = 1u8 << (PcStage::Ps as u8);
    let raw = plan.binding_reads.iter().enumerate().any(|(at, &index)| {
        index as usize == read
            && meta.routes[at].1 == Some(ViewKind::RawBuffer)
            && meta.bindings[at].stages.contains(&PcStage::Ps)
    });
    let promoted = plan.table_banks.iter().any(|&(bank, index)| {
        index == read
            && meta.cbv_banks[bank]
                .promotion
                .is_some_and(|p| p.stages & ps != 0)
    });
    let inline = meta
        .inline_cbvs
        .iter()
        .any(|v| v.table_slot == 0 && u32::from(v.entry_idx) == entry && v.stages & ps != 0);
    (raw || promoted || inline).then_some(read)
}

fn source(pass: &Pass<'_>, head: Head) -> Option<(u64, u32, u32)> {
    if let Some(slot) = head.slot {
        if !(slot.is_constant() || slot.is_raw()) || !slot.live(slot.length()) {
            return None;
        }
        return Some((slot.address, slot.bytes, slot.stride.max(1)));
    }
    if let Some(index) = head.index()
        && let Some(fact) = pass.pc.published().get(index, head.record)
    {
        if fact.has(Fact::ENDED | Fact::NULL | Fact::UNORDERED | Fact::UNSIZED | Fact::TYPED)
            || !fact.has(Fact::CONSTANT | Fact::BUFFER)
        {
            return None;
        }
        return Some((fact.address, fact.byte_length, fact.stride.max(1)));
    }
    if let Some(block) = table_constant(pass, head) {
        return Some((block.va(), block.for_bank(true).bytes(), 1));
    }
    let view = head.resolve()?;
    if !matches!(view, View::Placed(false, ..)) || !view.is_buffer() {
        return None;
    }
    let (_, address, len) = buffer_copy(&view)?;
    Some((
        address,
        len.try_into().ok()?,
        crate::descriptor::host::view_extent(&view)[1].max(1),
    ))
}

impl State {
    fn glow_size(&self) -> [u32; 2] {
        self.viewports
            .first()
            .map_or([0; 2], |v| [v.Width as u32, v.Height as u32])
    }

    fn read_glow(
        &self,
        entry: u32,
        address: u64,
        data: &mut [u8],
    ) -> Result<Option<crate::shadow::FedSpan>, &'static str> {
        use heapfeed::ColorCbvMemory::*;
        let len = data.len() as u64;
        let mut span = None;
        let from = if crate::pieces::holds(address, len) {
            let system =
                crate::pieces::readable_unwritten(address, len, crate::pieces::Reader::Constants)
                    .filter(|&p| p != address)
                    .ok_or("missing or GPU-written piece")?;
            let last = address + (len - 1);
            if system.checked_add(len - 1).is_none_or(|end| {
                crate::pieces::readable_unwritten(last, 1, crate::pieces::Reader::Constants)
                    != Some(end)
            }) {
                return Err("piece boundary");
            }
            system
        } else if self.upload_left(address).is_some_and(|left| left >= len) {
            address
        } else if heapfeed::holds(address, len) {
            // may_hold_gpu_write is deliberately true for *all* uncategorized
            // allocations with P3 off. In the native renderer these three
            // read-only globals come from the title's writeback side. Never
            // read the write-combined ReBAR mapping as a CPU source.
            if heapfeed::glow_excluded(address, len)
                || crate::regions::touches_taken(address as usize, data.len())
            {
                return Err("card range or withdrawn pool");
            }
            if heapfeed::may_hold_gpu_write(address, len) {
                let region = heapfeed::color_cbv_memory(address, len);
                // Frame heaps 1..3 are CPU writeback heaps (flip_ranges).
                // Outside these, restrict the Cobalt title-data contract
                // to the precise raw-view extents observed for this build.
                match region {
                    FrameHeap1 | FrameHeap2 | FrameHeap3 => {}
                    GpuPool | Other
                        if matches!((entry, len), (50, 2044) | (41, 16) | (55, 2048)) => {}
                    _ => return Err("unsupported fed region or size"),
                }
            }
            span = Some(crate::shadow::fed_span(address, len).ok_or("shadow owner mismatch")?);
            address
        } else if heapfeed::cpu_constants(address, len) {
            address
        } else if entry == 41 {
            return backing::read_41(address, data).map(|()| None);
        } else {
            let a = address as usize;
            if !crate::regions::in_committed_heap(a, data.len())
                || crate::regions::touches_owned(a, data.len())
                || crate::host::flights_write(a, a + data.len())
            {
                return Err("no live CPU backing");
            }
            address
        };
        if crate::regions::meets_guarded(from as usize, data.len())
            || !heapfeed::p3::read_checked(from as usize, data)
        {
            return Err("failed title read");
        }
        Ok(span)
    }

    // Check lifetime and ownership, never compare the current title bytes
    // with an earlier copy. The title is allowed to rewrite a live record.
    fn glow_valid(&self, entry: u32, copy: &Snapshot) -> bool {
        if copy.gpu == 0 || copy.head.slot.is_some_and(|s| !s.live(s.length())) {
            return false;
        }
        if let Some(card) = &copy.card {
            return entry == 41 && copy.bytes == 16 && card.valid(copy.source);
        }
        let bytes = u64::from(copy.bytes);
        if let Some(span) = &copy.span {
            return span.holds(copy.source, bytes)
                && !heapfeed::glow_excluded(copy.source, bytes)
                && !crate::regions::touches_taken(copy.source as usize, copy.bytes as usize);
        }
        let mut scratch = [0u8; 4096];
        matches!(
            self.read_glow(entry, copy.source, &mut scratch[..copy.bytes as usize]),
            Ok(None)
        )
    }

    pub(super) fn glow_current(&self, cache: &Cache, point: &Point) -> bool {
        let id = std::ptr::from_ref(point) as usize;
        let Some((_, mark)) = cache.marks.iter().find(|(key, _)| *key == id) else {
            return true;
        };
        let viewport = self.glow_size();
        for (i, &binding) in mark.iter().enumerate() {
            let Some((read, index)) = binding else {
                continue;
            };
            let Some(copy) = cache.copies[i].get(index) else {
                return false;
            };
            if copy.viewport != viewport
                || point.heads.get(read) != Some(&copy.head)
                || !self.glow_valid(ENTRIES[i], copy)
            {
                return false;
            }
        }
        true
    }

    pub(super) fn snapshot_glow(
        &self,
        native: &mut NativeState,
        point: &mut Point,
        rec: &mut PcRecorder,
        pass: &Pass<'_>,
    ) {
        let id = std::ptr::from_ref(&*point) as usize;
        native.glow.marks.retain(|(key, _)| *key != id);
        if pass.compute || !enabled() || pass.meta.plan.static_table.is_some() {
            return;
        }
        let reads = ENTRIES.map(|entry| pixel_read(pass.meta, entry));
        if !policy::selected(reads.map(|r| r.is_some())) {
            return;
        }
        let mut mark = [None; 3];
        for (i, read) in reads.into_iter().enumerate() {
            let Some(read) = read else { continue };
            let head = point.heads[read];
            let Some((address, bytes, stride)) = source(pass, head) else {
                note(i, "descriptor", 0);
                continue;
            };
            if !policy::accepts(ENTRIES[i], address, bytes) {
                note(i, "extent", bytes);
                continue;
            }
            let meta = pass.meta;
            let plan = &meta.plan;
            let room = (bytes + 16).next_multiple_of(256);
            let banks = || {
                plan.table_banks
                    .iter()
                    .filter_map(|&(bank, index)| (index == read).then_some(bank))
            };
            let bindings = || {
                plan.binding_reads
                    .iter()
                    .enumerate()
                    .filter_map(|(at, &index)| (index as usize == read).then_some(at))
            };
            if banks().next().is_none() && bindings().next().is_none() {
                // LMB's inline_rows already snapshots these on every packet.
                continue;
            }
            if banks().any(|bank| {
                plan.bank_reach(meta.cbv_banks[bank]) > room || plan.bank_min[bank] > bytes
            }) || bindings().any(|at| {
                meta.routes[at].1 != Some(ViewKind::RawBuffer)
                    || meta.bindings[at].key.access != PcResourceAccess::ReadOnly
                    || meta.bindings[at].metadata.raw_bias.is_none()
                    || meta.raw_read_policy(at).min() > bytes
            }) {
                note(i, "layout", bytes);
                continue;
            }
            let viewport = self.glow_size();
            let copies = &mut native.glow.copies[i];
            let candidate = copies.iter().rposition(|c| {
                c.head == head
                    && c.source == address
                    && c.viewport == viewport
                    && c.bytes == bytes
                    && c.stride == stride
                    && c.gpu != 0
            });
            let existing = candidate.filter(|&index| self.glow_valid(ENTRIES[i], &copies[index]));
            let reuse = existing.is_some();
            let mut observed = None;
            let mut exposure = None;
            let mut created = if existing.is_none() {
                // Invalidate revoked records without shifting the indices
                // held by other cached packets.
                if let Some(index) = candidate {
                    copies[index].gpu = 0;
                }
                let (gpu, span, card) = if ENTRIES[i] == 41
                    && crate::regions::touches_taken(address as usize, bytes as usize)
                {
                    match card::Card::capture(pass, head, address) {
                        Ok(card) => (card.gpu(), None, Some(card)),
                        Err(reason) => {
                            note(i, reason, bytes);
                            continue;
                        }
                    }
                } else {
                    let mut scratch = [0u8; 4096];
                    let data = &mut scratch[..bytes as usize];
                    let span = match self.read_glow(ENTRIES[i], address, data) {
                        Ok(s) => s,
                        Err(reason) => {
                            note(i, reason, bytes);
                            continue;
                        }
                    };
                    if ENTRIES[i] == 50 {
                        exposure = room::prepare(viewport, data);
                    } else if ENTRIES[i] == 55 {
                        observed = night::value(data);
                    }
                    // SAFETY: the source is checked and bounded to 4096 bytes
                    // and does not alias this list's immutable constants page.
                    let Ok(gpu) = (unsafe {
                        native.pages.constants(
                            &mut native.tally,
                            pass,
                            data.as_ptr(),
                            data.len(),
                            room / 4,
                        )
                    }) else {
                        note(i, "capacity", bytes);
                        continue;
                    };
                    (gpu, span, None)
                };
                Some(Snapshot {
                    head,
                    source: address,
                    viewport,
                    bytes,
                    stride,
                    span,
                    card,
                    gpu,
                })
            } else {
                None
            };
            let copy = match existing {
                Some(index) => &mut copies[index],
                None => created.as_mut().expect("new glow snapshot"),
            };
            let gpu = copy.gpu;
            if bindings().next().is_some() {
                let bound = if let Some(card) = &mut copy.card {
                    let Some(bound) = card.raw(pass, rec, stride) else {
                        note(i, "41 GPU descriptor capacity", bytes);
                        continue;
                    };
                    bound
                } else {
                    let Some((window, bias)) = pass.pc.records_place(gpu) else {
                        note(i, "raw window", bytes);
                        continue;
                    };
                    if bindings().any(|at| {
                        !meta.raw_read_policy(at).window_fits(
                            u64::from(bytes),
                            bias,
                            window.bytes,
                            true,
                        )
                    }) {
                        note(i, "raw bounds", bytes);
                        continue;
                    }
                    Bound::pooled(window.handle, bias, bytes, stride)
                };
                for at in bindings() {
                    point.put(&meta.bindings[at], &bound);
                }
            }
            for bank in banks() {
                point.banks[bank] = gpu;
            }
            // Publish only after every required target has been bound.
            let index = if let Some(copy) = created {
                if let Some(decision) = exposure {
                    decision.commit();
                }
                if let Some(value) = observed {
                    night::bound(pass.list, viewport, address, bytes, value);
                }
                if let Some(card) = &copy.card {
                    card.bound(pass.list, viewport);
                }
                static FIRST: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
                FIRST[i].call_once(|| {
                    tracing::info!(
                        entry = ENTRIES[i],
                        bytes,
                        fed = copy.span.is_some(),
                        region = heapfeed::color_cbv_memory(address, bytes.into()) as usize,
                        "glow copy: first bound snapshot"
                    );
                });
                copies.push(copy);
                copies.len() - 1
            } else if let Some(index) = existing {
                if index + 1 < copies.len() {
                    static RETURNED: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
                    RETURNED[i].call_once(|| {
                        tracing::info!(entry = ENTRIES[i], "glow copy: earlier snapshot rebound");
                    });
                }
                index
            } else {
                continue;
            };
            mark[i] = Some((read, index));
            note(i, if reuse { "reused" } else { "copied" }, bytes);
        }
        if mark != [None; 3] {
            native.glow.marks.push((id, mark));
        }
    }
}
