//! Optional screen-space contact occlusion in the full-resolution standalone lane.
use super::*;
use crate::rrdecode::frontdoor::{direct_light_candidate, direct_light_output};

#[cfg(screen_ao_shader)]
pub(super) const CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/screen_ao.dxil"));
#[cfg(not(screen_ao_shader))]
const CODE: &[u8] = &[];

pub(super) fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static SCREEN: OnceLock<Option<Pass>> = OnceLock::new();
    SCREEN
        .get_or_init(|| {
            if !config::opted_in(std::env::var_os("LARP_RTAO_SCREEN_SPACE").as_deref()) {
                return None;
            }
            if CODE.is_empty() {
                tracing::warn!("Screen AO requires a build with DXC; keeping standalone RTAO");
                return None;
            }
            gpu::supported(device).ok()?;
            match gpu::make_pass(device, CODE) {
                Ok(pass) => {
                    tracing::info!("Standalone AO: screen-space pipeline ready");
                    Some(pass)
                }
                Err(error) => {
                    tracing::warn!(?error, "Screen AO unavailable; keeping standalone RTAO");
                    None
                }
            }
        })
        .as_ref()
}

pub(super) fn dispatch(
    list: &HostList,
    frame: Frame<'_>,
    reads: [Source<'_>; 3],
    pass: &Pass,
) -> Result<ID3D12Resource, Refusal> {
    gpu::on_the_direct_queue(list).map_err(|_| Refusal::Dispatch)?;
    let host = crate::host::host().ok_or(Refusal::Dispatch)?;
    let lane = Lane::Indirect;
    if !lane.enabled(frame.params) || frame.size.contains(&0) {
        return Err(Refusal::Dispatch);
    }
    let mut ring = RINGS[lane as usize]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let slot = ring_of_size(&mut ring, lane, frame.size)
        .take(host)
        .map_err(|_| Refusal::Dispatch)?;
    // Do not consume the caller's direct-output scope until binding succeeds.
    let direct = direct_light_candidate()
        .filter(|(_, format)| *format == lane.format())
        .and_then(|(out, _)| slot.bind_direct(host, list, reads, &out).map(|v| (out, v)));
    let views = match &direct {
        Some((_, views)) => *views,
        None => slot
            .bind_views_with_sun(host, list, reads, None)
            .ok_or(Refusal::Dispatch)?,
    };
    let dispatch = Dispatch {
        pass,
        slot: &slot,
        views,
        scene: Scene { near: 0, far: None },
        sun_records: None,
        sun_stats: false,
        bounce: None,
        size: frame.size,
        words: frame.words(),
    };
    crate::cardzones::own(list, lane.zone());
    dispatch.keep(list);
    let output = if let Some((out, _)) = direct {
        direct_light_output(list, |target, format| {
            if target != &out || format != lane.format() {
                return Err(Refusal::Dispatch);
            }
            list.keep(target);
            dispatch.encode_screen(list, true);
            Ok(())
        })
        .ok_or(Refusal::Dispatch)??;
        out
    } else {
        dispatch.encode_screen(list, false);
        slot.texture().clone()
    };
    for read in reads {
        list.keep(read.resource);
    }
    slot.lend_screen(list);
    list.after_signal(move |f| {
        if f.queue == crate::queues::GRAPHICS && !matches!(f.value, 0 | u64::MAX) {
            SUBMITTED[Lane::Indirect as usize].fetch_add(1, Relaxed);
        }
    });
    Ok(output)
}
