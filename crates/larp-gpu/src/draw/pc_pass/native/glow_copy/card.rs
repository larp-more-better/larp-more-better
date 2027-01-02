// SPDX-License-Identifier: GPL-3.0-or-later
//! Only the 16-byte, table-0 pixel entry 41 may use this path. Its title
//! mapping can be stale. Capture the first ordered GPU value per list and
//! viewport, using the same barriers and cross-queue tracking as a padded CBV.
use super::*;

const LEN: u64 = 16;
const ROOM: u64 = 256;

pub(super) struct Card {
    owner: Arc<Shadow>,
    epochs: (u64, u64),
    buffer: ID3D12Resource,
    offset: u64,
    raw: Option<Bound>,
}

impl Card {
    pub(super) fn valid(&self, address: u64) -> bool {
        // Most packets keep both registries unchanged. If an unrelated
        // buffer changed, the exact same live owner is still acceptable.
        let epochs = crate::shadow::taken_epochs();
        self.epochs == epochs
            || (crate::shadow::taken_for_snapshot(address, LEN)
                .is_some_and(|s| Arc::ptr_eq(&s, &self.owner))
                && epochs == crate::shadow::taken_epochs())
    }

    pub(super) fn gpu(&self) -> u64 {
        // SAFETY: this resource is retained by the list, offset is the
        // aligned start of a complete room reserved by card_constants_padded.
        unsafe { self.buffer.GetGPUVirtualAddress() + self.offset }
    }

    pub(super) fn raw(
        &mut self,
        pass: &Pass<'_>,
        rec: &mut PcRecorder,
        stride: u32,
    ) -> Option<Bound> {
        if self.raw.is_none() {
            // Exact-length SRV. Never place the card allocation in the
            // upload pages' records window or the title address cache.
            let view = pass.pc.transient_raw(
                pass.list,
                &mut rec.slots,
                (&self.buffer, self.offset, None),
                LEN as u32,
                false,
            )?;
            if view.id > larp_shader_abi::pc::PC_MAX_VIEW_ID || view.raw_bias != 0 {
                return None;
            }
            self.raw = Some(Bound {
                stride,
                ..Bound::listed(&view, rec.slots.unread_words, Listed::Transient)
            });
        }
        Some(pass.settle(&mut rec.slots, self.raw.as_mut()?))
    }

    pub(super) fn capture(pass: &Pass<'_>, head: Head, address: u64) -> Result<Self, &'static str> {
        let epochs = crate::shadow::taken_epochs();
        let owner =
            crate::shadow::taken_for_snapshot(address, LEN).ok_or("41 no live GPU owner")?;
        if head.carried_raw().is_some()
            && !head
                .exact_raw(pass.pc)
                .is_some_and(|v| v.matches_owner(owner.id()))
        {
            return Err("41 stale raw owner");
        }
        if let Some(index) = head.index()
            && let Some(fact) = pass.pc.published().get(index, head.record)
            && (fact.address != address
                || fact.byte_length != LEN as u32
                || (fact.owner != 0 && fact.owner != owner.id()))
        {
            return Err("41 stale published owner");
        }
        if epochs != crate::shadow::taken_epochs() {
            return Err("41 GPU mapping changed");
        }
        let list = pass.list;
        let (zero, _) = zero_cb().ok_or("41 no padding")?;
        owner.refresh(list, address, LEN, Ask::sized(Who::TableCbv, LEN));
        list.hold_copy(&owner);
        list.keep(&owner.buffer);
        let (buffer, offset) = list
            .card_constants_padded(&owner, address, LEN, ROOM, zero)
            .ok_or("41 GPU copy capacity")?;
        list.keep(&buffer);
        let card = Self {
            owner,
            epochs,
            buffer,
            offset,
            raw: None,
        };
        if !card.valid(address) {
            return Err("41 GPU owner retired");
        }
        Ok(card)
    }

    pub(super) fn bound(&self, list: &HostList, viewport: [u32; 2]) {
        static BOUND: AtomicU64 = AtomicU64::new(0);
        let count = BOUND.fetch_add(1, Relaxed) + 1;
        if count.is_power_of_two() {
            let id = list.id();
            tracing::info!(
                list = id,
                owner = self.owner.id(),
                raw = self.raw.is_some(),
                ?viewport,
                count,
                "glow copy: entry 41 GPU snapshot bound"
            );
            list.after_signal(move |f| {
                tracing::info!(
                    list = id,
                    queue = f.queue,
                    fence = f.value,
                    count,
                    "glow copy: entry 41 GPU list submitted"
                );
            });
        }
    }
}

#[cfg(all(test, feature = "runtime-shader-compiler"))]
#[path = "card_test.rs"]
mod tests;
