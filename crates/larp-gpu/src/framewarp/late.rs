//! Frame Warp on a present that Streamline's frame generation takes. The title's picture is turned
//! to the newest input in the back buffer before the interface is drawn over it, so the interface
//! stays exact. DLSS-G gets the turned picture without the interface and the turn itself
//! ([`Field`]), so the frames it makes lie between two turned ones.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;

use super::field::Field;
use super::{COPY_DEST, COPY_SOURCE, Context, Due, Motion, OUTPUT_REST, Output, READ, Stamp, texture};
use crate::dlssfg::PICTURE_REST;
use crate::host::{Host, HostList, transition};

/// A title frame as its upscaler was asked for it.
pub(crate) struct Frame {
    pub drawn: Stamp,
    pub depth: ID3D12Resource,
    pub render: [u32; 2],
    pub inverted: bool,
    pub reset: bool,
}

/// What Streamline is told of a frame that went through [`record`].
pub(crate) struct Warped {
    /// Whether the picture was turned; `field` is zero when not.
    pub turned: bool,
    pub field: ID3D12Resource,
    pub field_size: [u32; 2],
}

struct Late {
    context: Context,
    kept: ID3D12Resource,
    field: Field,
    earlier: Option<Stamp>,
    omega: [f64; 2],
}

static LATE: Mutex<Option<Late>> = Mutex::new(None);
/// Frames recorded, and the newest whose list has finished and been reset.
static SENT: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);

/// Held by a frame's list until its next reset, which comes after the card finished it.
struct Flight(u64);

impl Drop for Flight {
    fn drop(&mut self) {
        DONE.fetch_max(self.0, Relaxed);
    }
}

/// Turns the title's picture in `back` (in `COPY_DEST`, left there) to the newest input. Nothing is
/// drawn over it yet.
pub(crate) fn record(host: &Host, copy: &HostList, back: &ID3D12Resource) -> Option<Warped> {
    if !super::wanted() || !super::with_fg() {
        return None;
    }
    let frame = crate::dlssfg::for_late_warp()?;
    // The field has no depth: it cannot hold the shift of the parallax warp.
    if frame.drawn.input.first_person && super::parallax_enabled() {
        return None;
    }
    // SAFETY: live textures.
    let (picture, depth) = unsafe { (back.GetDesc(), frame.depth.GetDesc()) };
    let size = [picture.Width as u32, picture.Height];
    let format = crate::host::swap_format(picture.Format)?;
    let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
    if late.as_ref().is_none_or(|l| !l.context.matches(size, format, frame.render, depth.Format)) {
        // Lists in the air still use the old one; this list finishes after them.
        if let Some(old) = late.take() {
            copy.hold(Box::new(old));
        }
        *late = Some(Late {
            context: Context::new(host, size, format, frame.render, depth.Format)?,
            kept: texture(size, format, false, PICTURE_REST)?,
            field: Field::new(&host.device, size)?,
            earlier: None,
            omega: [0.0; 2],
        });
        tracing::info!(?size, ?format, "Frame Warp: on with Streamline's frame generation");
    }
    let Late { context, kept, field, earlier, omega } = late.as_mut()?;
    let current = frame.drawn;
    let prior = earlier.replace(current);
    let motion = Motion::new(prior.unwrap_or(current), current, omega, frame.reset || prior.is_none());

    let sent = SENT.fetch_add(1, Relaxed) + 1;
    copy.hold(Box::new(Flight(sent)));
    let fence = [Due { graphics: DONE.load(Relaxed), shown: 0 }, Due { graphics: sent, shown: 0 }];
    let list = copy.list();
    // SAFETY: the present's open list and textures that outlive it.
    unsafe {
        list.ResourceBarrier(&[transition(back, COPY_DEST, COPY_SOURCE), transition(kept, PICTURE_REST, COPY_DEST)]);
        list.CopyResource(&*kept, back);
        list.ResourceBarrier(&[transition(back, COPY_SOURCE, COPY_DEST), transition(kept, COPY_DEST, READ)]);
    }
    // Its compute pass reads `kept`; the warp takes it at rest.
    let prepared = context.prepare(host, list, fence, back, COPY_DEST, kept, &frame.depth, &motion, frame.inverted);
    // SAFETY: as above.
    unsafe { list.ResourceBarrier(&[transition(kept, READ, PICTURE_REST)]) };
    let output = if prepared {
        match context.record(host, list, fence, kept, None, &frame.depth, &motion, 1.0, frame.inverted, None) {
            Some(Output::Texture(output, made)) if made == format => Some(output.clone()),
            _ => None,
        }
    } else {
        None
    };
    let turn = output.as_ref().and(context.turn);
    if !field.record(list, turn) {
        return None;
    }
    if let Some(output) = &output {
        const { assert!(OUTPUT_REST.0 & COPY_SOURCE.0 != 0) };
        // SAFETY: as above; the output rests where a copy reads it.
        unsafe { list.CopyResource(back, output) };
    }
    Some(Warped { turned: output.is_some(), field: field.texture.clone(), field_size: field.size })
}
