// SPDX-License-Identifier: GPL-3.0-or-later
//! Table 0, entry 41 is a single 16-byte title constant. Called only after
//! the normal piece, list upload, fed-heap and certified-pool routes.
use crate::{bufobj, heapfeed, host, regions, safecopy, shadow, titleviews, watch, wcdemand};
use std::sync::Arc;

const BYTES: usize = 16;

fn check_owner(at: usize, len: usize) -> Result<(), &'static str> {
    let end = at.checked_add(len).ok_or("41 range overflow")?;
    if heapfeed::holds(at as u64, 1) || heapfeed::holds((end - 1) as u64, 1) {
        return Err("41 overlaps fed heap");
    }
    if regions::touches_owned(at, len) {
        return Err(if regions::touches_taken(at, len) {
            "41 taken buffer"
        } else {
            "41 GPU alias pool"
        });
    }
    if host::flights_write(at, end) {
        return Err("41 GPU write in flight");
    }
    Ok(())
}

pub(super) fn read_41(address: u64, data: &mut [u8]) -> Result<(), &'static str> {
    if data.len() != BYTES || !address.is_multiple_of(4) || shadow::in_null_page(address) {
        return Err("41 invalid address or extent");
    }
    let at = usize::try_from(address).map_err(|_| "41 address overflow")?;
    check_owner(at, BYTES)?;
    if regions::meets_guarded(at, BYTES) || wcdemand::overlaps_sparse(at, BYTES) {
        return Err("41 guarded or sparse");
    }

    // Only the upload class keeps title memory authoritative. Never read a
    // GPU mirror or wait for a readback while packing a draw.
    let upload = bufobj::holding(at);
    if let Some(obj) = &upload {
        if !obj.in_class() || obj.lock_open() {
            return Err("41 retired or open upload");
        }
        if obj
            .start
            .checked_add(obj.len)
            .is_none_or(|end| end < at + BYTES)
        {
            return Err("41 upload boundary");
        }
    }

    let mut bytes = [0u8; BYTES];
    let stable = regions::in_committed_heap(at, BYTES) || regions::in_execute_read(at, BYTES);
    if stable || upload.is_some() || regions::in_live_read_source(at, BYTES) {
        // read_checked acquires its own mapping guard when needed.
        if !heapfeed::p3::read_checked(at, &mut bytes) {
            return Err("41 title read failed");
        }
        if let Some(obj) = upload {
            if !obj.in_class()
                || obj.lock_open()
                || !bufobj::holding(at).is_some_and(|current| Arc::ptr_eq(&obj, &current))
            {
                return Err("41 upload changed");
            }
        } else if !stable && !regions::in_live_read_source(at, BYTES) {
            return Err("41 retired live allocation");
        }
    } else {
        // Pin the mapping across validation and copy. Do not nest the
        // read_checked guard or fall back to an arbitrary readable pointer.
        let _mapping = watch::title_memory_reading_now(at, BYTES).ok_or("41 remapping")?;
        if !titleviews::shown(at, BYTES) {
            return Err("41 no registered title backing");
        }
        // Title views can expose one physical block at multiple addresses.
        // Check the corresponding bytes in each alias, including a split
        // constant at the end of a 64 KiB title block.
        const BLOCK: usize = 64 << 10;
        let mut cursor = at;
        while cursor < at + BYTES {
            let offset = cursor % BLOCK;
            let len = (BLOCK - offset).min(at + BYTES - cursor);
            for alias in titleviews::aliases_of_block(cursor - offset) {
                let other = alias.checked_add(offset).ok_or("41 alias overflow")?;
                check_owner(other, len).map_err(|_| "41 conflicting GPU alias")?;
            }
            cursor += len;
        }
        if !safecopy::copy_known(at as *const u8, bytes.as_mut_ptr(), BYTES) {
            return Err("41 mapped read failed");
        }
    }
    check_owner(at, BYTES)?;
    data.copy_from_slice(&bytes);
    Ok(())
}
