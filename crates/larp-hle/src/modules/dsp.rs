// SPDX-License-Identifier: GPL-3.0-or-later
// Includes DSP integration from dasidk/bandaid and overlap-save FFT lineage from
// RicerBoy/DropItLikeItsHot; modified 2026-12-10 for larp (see THIRD-PARTY.md).

//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution with a 2048-point radix-2 FFT.
//! Unsupported stream kinds, channel counts, or block sizes output silence.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{Ordering, fence};
use std::sync::{Mutex, OnceLock};

#[path = "dsp_fft.rs"]
mod fft;

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;
const FFT_SIZE: usize = 2048;
const HALF_BINS: usize = 1024;
#[cfg(test)]
const FFT_LOG2: u32 = 11;
const IR_SENTINEL: u32 = 0xFFFF_ACE1;
const IFFT_SCALE: f32 = 2.0 / (FFT_SIZE as f32);

#[cfg(test)]
struct FftPlan {
    bit_rev: [u16; FFT_SIZE],
    fwd_re: Vec<f32>,
    fwd_im: Vec<f32>,
    inv_re: Vec<f32>,
    inv_im: Vec<f32>,
}

#[cfg(test)]
static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

#[cfg(test)]
fn fft_plan() -> &'static FftPlan {
    FFT_PLAN.get_or_init(|| {
        let mut bit_rev = [0u16; FFT_SIZE];
        let shift = u16::BITS - FFT_LOG2;
        for i in 0..FFT_SIZE {
            bit_rev[i] = (i as u16).reverse_bits() >> shift;
        }
        let mut fwd_re = Vec::with_capacity(FFT_SIZE - 1);
        let mut fwd_im = Vec::with_capacity(FFT_SIZE - 1);
        let mut inv_re = Vec::with_capacity(FFT_SIZE - 1);
        let mut inv_im = Vec::with_capacity(FFT_SIZE - 1);
        for stage in 0..FFT_LOG2 {
            let half = 1usize << stage;
            let len = (half << 1) as f64;
            for k in 0..half {
                let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                let (sin, cos) = angle.sin_cos();
                let (c, s) = (cos as f32, sin as f32);
                fwd_re.push(c);
                fwd_im.push(-s);
                inv_re.push(c);
                inv_im.push(s);
            }
        }
        FftPlan {
            bit_rev,
            fwd_re,
            fwd_im,
            inv_re,
            inv_im,
        }
    })
}

#[cfg(test)]
#[inline(always)]
fn fft_butterfly_block(
    are: &mut [f32],
    aim: &mut [f32],
    bre: &mut [f32],
    bim: &mut [f32],
    wr: &[f32],
    wi: &[f32],
) {
    let len = are
        .len()
        .min(aim.len())
        .min(bre.len())
        .min(bim.len())
        .min(wr.len())
        .min(wi.len());
    let are = &mut are[..len];
    let aim = &mut aim[..len];
    let bre = &mut bre[..len];
    let bim = &mut bim[..len];
    let wr = &wr[..len];
    let wi = &wi[..len];
    for k in 0..len {
        let (ar, ai) = (are[k], aim[k]);
        let (br, bi) = (bre[k], bim[k]);
        let (cr, ci) = (wr[k], wi[k]);
        let tr = br * cr - bi * ci;
        let ti = br * ci + bi * cr;
        are[k] = ar + tr;
        aim[k] = ai + ti;
        bre[k] = ar - tr;
        bim[k] = ai - ti;
    }
}

/// In-place radix-2 DIT FFT over split real/imaginary arrays (unnormalized for
/// both forward and inverse) so butterfly stages auto-vectorize cleanly.
#[cfg(test)]
fn fft(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], inverse: bool) {
    let plan = fft_plan();
    for i in 0..FFT_SIZE {
        let j = plan.bit_rev[i] as usize;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let (tw_re, tw_im) = if inverse {
        (plan.inv_re.as_slice(), plan.inv_im.as_slice())
    } else {
        (plan.fwd_re.as_slice(), plan.fwd_im.as_slice())
    };
    // Stage 0 (half = 1): twiddle is (1.0, 0.0).
    for (rc, ic) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
        let (ar, br) = (rc[0], rc[1]);
        let (ai, bi) = (ic[0], ic[1]);
        rc[0] = ar + br;
        rc[1] = ar - br;
        ic[0] = ai + bi;
        ic[1] = ai - bi;
    }
    // Stage 1 (half = 2): two butterflies per 4-element block.
    let (c0r, c0i, c1r, c1i) = (tw_re[1], tw_im[1], tw_re[2], tw_im[2]);
    for (rc, ic) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
        let (t0r, t0i) = (rc[2] * c0r - ic[2] * c0i, rc[2] * c0i + ic[2] * c0r);
        let (t1r, t1i) = (rc[3] * c1r - ic[3] * c1i, rc[3] * c1i + ic[3] * c1r);
        let (a0r, a0i, a1r, a1i) = (rc[0], ic[0], rc[1], ic[1]);
        rc[0] = a0r + t0r;
        ic[0] = a0i + t0i;
        rc[2] = a0r - t0r;
        ic[2] = a0i - t0i;
        rc[1] = a1r + t1r;
        ic[1] = a1i + t1i;
        rc[3] = a1r - t1r;
        ic[3] = a1i - t1i;
    }
    for stage in 2..FFT_LOG2 {
        let half = 1usize << stage;
        let step = half << 1;
        let wr = &tw_re[(half - 1)..(half - 1 + half)];
        let wi = &tw_im[(half - 1)..(half - 1 + half)];
        for (rc, ic) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
            let (are, bre) = rc.split_at_mut(half);
            let (aim, bim) = ic.split_at_mut(half);
            fft_butterfly_block(are, aim, bre, bim, wr, wi);
        }
    }
}

struct ConvolutionState {
    ir_re: Vec<f32>,
    ir_im: Vec<f32>,
    num_partitions: usize,
    ring_re: Vec<f32>,
    ring_im: Vec<f32>,
    ring_nonzero: Vec<bool>,
    nonzero_count: usize,
    ring_head: usize,
    prev_input: Box<[f32; BLOCK_SIZE]>,
    prev_silent: bool,
    fft_buf: Box<fft::Spectrum>,
}

impl ConvolutionState {
    /// Parses a partitioned frequency-domain IR for mono 1024-sample convolution.
    fn from_desc(desc: &StreamDesc) -> Option<Self> {
        let (kind, frames, channels, ir_floats, ir) =
            (desc.kind, desc.frames, desc.channels, desc.ir_floats, desc.ir);
        if kind != CONVOLUTION || channels != 1 || frames != BLOCK_SIZE as u32 || ir.is_null() {
            return None;
        }
        let mut num_partitions = (ir_floats as usize) / FFT_SIZE;
        if num_partitions == 0 {
            return None;
        }
        // SAFETY: `ir` is non-null and the title provides at least `ir_floats` f32 values.
        let ir_slice = unsafe { std::slice::from_raw_parts(ir, num_partitions * FFT_SIZE) };
        if ir_slice[(num_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
            num_partitions -= 1;
        }
        if num_partitions == 0 {
            return None;
        }
        let mut ir_re = Vec::with_capacity(num_partitions * HALF_BINS);
        let mut ir_im = Vec::with_capacity(num_partitions * HALF_BINS);
        for p in 0..num_partitions {
            let part = &ir_slice[p * FFT_SIZE..(p + 1) * FFT_SIZE];
            for b in 0..HALF_BINS {
                ir_re.push(part[2 * b]);
                ir_im.push(part[2 * b + 1]);
            }
        }
        Some(Self {
            ir_re,
            ir_im,
            num_partitions,
            ring_re: vec![0.0; num_partitions * HALF_BINS],
            ring_im: vec![0.0; num_partitions * HALF_BINS],
            ring_nonzero: vec![false; num_partitions],
            nonzero_count: 0,
            ring_head: 0,
            prev_input: Box::new([0.0; BLOCK_SIZE]),
            prev_silent: true,
            fft_buf: Box::new(fft::Spectrum::ZERO),
        })
    }

    fn reset(&mut self) {
        self.ring_re.fill(0.0);
        self.ring_im.fill(0.0);
        self.ring_nonzero.fill(false);
        self.nonzero_count = 0;
        self.ring_head = 0;
        self.prev_input.fill(0.0);
        self.prev_silent = true;
    }

    fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
        let n = self.num_partitions;
        let head = self.ring_head;
        let head_offset = head * HALF_BINS;
        let curr_input = &input[..BLOCK_SIZE];
        let curr_silent = curr_input.iter().all(|&x| x == 0.0);

        if self.prev_silent && curr_silent {
            if self.ring_nonzero[head] {
                self.ring_re[head_offset..head_offset + HALF_BINS].fill(0.0);
                self.ring_im[head_offset..head_offset + HALF_BINS].fill(0.0);
                self.ring_nonzero[head] = false;
                self.nonzero_count -= 1;
            }
            if self.nonzero_count == 0 {
                output[..BLOCK_SIZE].fill(0.0);
                self.ring_head = if head + 1 == n { 0 } else { head + 1 };
                return;
            }
        } else {
            let curr_arr: &[f32; BLOCK_SIZE] = curr_input.try_into().unwrap();
            let plan = fft::fft_plan();
            fft::pack_overlap_save(&self.prev_input, curr_arr, &mut self.fft_buf, plan);
            if curr_silent {
                self.prev_input.fill(0.0);
                self.prev_silent = true;
            } else {
                self.prev_input.copy_from_slice(curr_input);
                self.prev_silent = false;
            }

            fft::fft1024::<false, false>(&mut self.fft_buf, plan);
            fft::r2c_unpack_slices(
                &self.fft_buf,
                &mut self.ring_re[head_offset..head_offset + HALF_BINS],
                &mut self.ring_im[head_offset..head_offset + HALF_BINS],
                plan,
            );
            if !self.ring_nonzero[head] {
                self.ring_nonzero[head] = true;
                self.nonzero_count += 1;
            }
        }

        let acc_re = &mut self.fft_buf.re;
        let acc_im = &mut self.fft_buf.im;
        let mut acc_started = false;
        for k in 0..n {
            let slot = if head >= k { head - k } else { head + n - k };
            if !self.ring_nonzero[slot] {
                continue;
            }
            let r_off = slot * HALF_BINS;
            let h_off = k * HALF_BINS;
            let xr = &self.ring_re[r_off..r_off + HALF_BINS];
            let xi = &self.ring_im[r_off..r_off + HALF_BINS];
            let hr = &self.ir_re[h_off..h_off + HALF_BINS];
            let hi = &self.ir_im[h_off..h_off + HALF_BINS];
            if !acc_started {
                cmul_set(acc_re, acc_im, xr, xi, hr, hi);
                acc_started = true;
            } else {
                cmul_acc(acc_re, acc_im, xr, xi, hr, hi);
            }
        }
        if !acc_started {
            acc_re.fill(0.0);
            acc_im.fill(0.0);
        }

        self.ring_head = if head + 1 == n { 0 } else { head + 1 };

        let plan = fft::fft_plan();
        fft::c2r_pack(&mut self.fft_buf, plan);
        fft::bit_reverse_swap(&mut self.fft_buf, plan);
        fft::fft1024::<true, false>(&mut self.fft_buf, plan);

        let gain_start = gains[0];
        let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
        for j in 0..fft::CFFT_HALF {
            let i0 = 2 * j;
            let i1 = i0 + 1;
            let g0 = gain_start + gain_step * (i0 as f32);
            let g1 = gain_start + gain_step * (i1 as f32);
            output[i0] = self.fft_buf.re[fft::CFFT_HALF + j] * IFFT_SCALE * g0;
            output[i1] = self.fft_buf.im[fft::CFFT_HALF + j] * IFFT_SCALE * g1;
        }
    }
}


#[inline]
fn cmul_set(dst_re: &mut [f32], dst_im: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: AVX2+FMA checked above; all slices have length HALF_BINS (1024, divisible by 8).
        unsafe { cmul_set_avx2(dst_re, dst_im, xr, xi, hr, hi) };
        return;
    }
    cmul_set_scalar(dst_re, dst_im, xr, xi, hr, hi);
}

#[inline]
fn cmul_acc(dst_re: &mut [f32], dst_im: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
        // SAFETY: AVX2+FMA checked above; all slices have length HALF_BINS (1024, divisible by 8).
        unsafe { cmul_acc_avx2(dst_re, dst_im, xr, xi, hr, hi) };
        return;
    }
    cmul_acc_scalar(dst_re, dst_im, xr, xi, hr, hi);
}

fn cmul_set_scalar(dst_re: &mut [f32], dst_im: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    for b in 0..HALF_BINS {
        dst_re[b] = xr[b] * hr[b] - xi[b] * hi[b];
        dst_im[b] = xr[b] * hi[b] + xi[b] * hr[b];
    }
}

fn cmul_acc_scalar(dst_re: &mut [f32], dst_im: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    for b in 0..HALF_BINS {
        dst_re[b] += xr[b] * hr[b] - xi[b] * hi[b];
        dst_im[b] += xr[b] * hi[b] + xi[b] * hr[b];
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn cmul_set_avx2(dst_re: &mut [f32], dst_im: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    use std::arch::x86_64::{_mm256_fmadd_ps, _mm256_fmsub_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_storeu_ps};
    debug_assert_eq!(dst_re.len(), HALF_BINS);
    debug_assert_eq!(dst_im.len(), HALF_BINS);
    debug_assert_eq!(xr.len(), HALF_BINS);
    debug_assert_eq!(xi.len(), HALF_BINS);
    debug_assert_eq!(hr.len(), HALF_BINS);
    debug_assert_eq!(hi.len(), HALF_BINS);
    let mut b = 0;
    while b < HALF_BINS {
        // SAFETY: b + 8 <= HALF_BINS and all slices have length HALF_BINS.
        unsafe {
            let vxr = _mm256_loadu_ps(xr.as_ptr().add(b));
            let vxi = _mm256_loadu_ps(xi.as_ptr().add(b));
            let vhr = _mm256_loadu_ps(hr.as_ptr().add(b));
            let vhi = _mm256_loadu_ps(hi.as_ptr().add(b));
            let prod_re = _mm256_fmsub_ps(vxr, vhr, _mm256_mul_ps(vxi, vhi));
            let prod_im = _mm256_fmadd_ps(vxr, vhi, _mm256_mul_ps(vxi, vhr));
            _mm256_storeu_ps(dst_re.as_mut_ptr().add(b), prod_re);
            _mm256_storeu_ps(dst_im.as_mut_ptr().add(b), prod_im);
        }
        b += 8;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn cmul_acc_avx2(dst_re: &mut [f32], dst_im: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    use std::arch::x86_64::{_mm256_fmadd_ps, _mm256_fnmadd_ps, _mm256_loadu_ps, _mm256_storeu_ps};
    debug_assert_eq!(dst_re.len(), HALF_BINS);
    debug_assert_eq!(dst_im.len(), HALF_BINS);
    debug_assert_eq!(xr.len(), HALF_BINS);
    debug_assert_eq!(xi.len(), HALF_BINS);
    debug_assert_eq!(hr.len(), HALF_BINS);
    debug_assert_eq!(hi.len(), HALF_BINS);
    let mut b = 0;
    while b < HALF_BINS {
        // SAFETY: b + 8 <= HALF_BINS and all slices have length HALF_BINS.
        unsafe {
            let vxr = _mm256_loadu_ps(xr.as_ptr().add(b));
            let vxi = _mm256_loadu_ps(xi.as_ptr().add(b));
            let vhr = _mm256_loadu_ps(hr.as_ptr().add(b));
            let vhi = _mm256_loadu_ps(hi.as_ptr().add(b));
            let vdr = _mm256_loadu_ps(dst_re.as_ptr().add(b));
            let vdi = _mm256_loadu_ps(dst_im.as_ptr().add(b));
            let acc_re = _mm256_fnmadd_ps(vxi, vhi, _mm256_fmadd_ps(vxr, vhr, vdr));
            let acc_im = _mm256_fmadd_ps(vxi, vhr, _mm256_fmadd_ps(vxr, vhi, vdi));
            _mm256_storeu_ps(dst_re.as_mut_ptr().add(b), acc_re);
            _mm256_storeu_ps(dst_im.as_mut_ptr().add(b), acc_im);
        }
        b += 8;
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<std::cell::UnsafeCell<Status>>,
    convolution: Option<ConvolutionState>,
    ahead: Option<Mutex<AheadStream>>,
}

struct AheadJob {
    gains: [f32; 2],
    output: usize,
    ticket: u32,
}

struct AheadStream {
    conv: ConvolutionState,
    staging_input: Box<[f32; BLOCK_SIZE]>,
    pending: Option<AheadJob>,
    submitted: u32,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

fn parse_dsp_ahead(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
}

fn dsp_ahead_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_dsp_ahead(std::env::var("LARP_DSP_AHEAD").ok().as_deref());
        if on {
            tracing::info!(
                "audio DSP: bounded async convolution offload enabled (LARP_DSP_AHEAD=1)"
            );
        }
        on
    })
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    activate_with_mode(dsp, desc, status, stream, dsp_ahead_enabled())
}

fn activate_with_mode(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
    want_ahead: bool,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let conv = ConvolutionState::from_desc(desc);
    let (convolution, ahead) = match conv {
        Some(c) if want_ahead && ahead::ensure_worker() => (
            None,
            Some(Mutex::new(AheadStream {
                conv: c,
                staging_input: Box::new([0.0; BLOCK_SIZE]),
                pending: None,
                submitted: 0,
            })),
        ),
        other => (other, None),
    };
    let use_ahead = ahead.is_some();
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(std::cell::UnsafeCell::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        })),
        convolution,
        ahead,
    });
    let status_ptr = new.status.get().cast_const();
    let raw = Box::into_raw(new);
    if use_ahead {
        ahead::register(raw as usize);
    }
    // SAFETY: checked non-null.
    unsafe {
        status.write(status_ptr);
        stream.write(raw);
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    ahead::unregister(stream as usize);
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    if let Some(ahead_lock) = &stream.ahead {
        let mut ahead_state = ahead_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = ahead_state.pending.take() {
            ahead::complete_job(&mut ahead_state, job, stream.status.get());
        }
    }
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on the CPU (or asynchronously when `LARP_DSP_AHEAD=1`); unsupported
/// modes write silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: `stream` is valid until `XDspDeactivate`; inspect shared `ahead` first
    // without creating `&mut Stream` while a background worker may hold `&Stream`.
    let (stream_ref, command_ref) = unsafe { (&*stream, &*command) };
    if let Some(ahead_lock) = &stream_ref.ahead {
        let next = ahead::submit(stream_ref, stream as usize, ahead_lock, command_ref);
        if !ticket.is_null() {
            // SAFETY: optional out parameter.
            unsafe { ticket.write(next) };
        }
        return S_OK;
    }
    // SAFETY: synchronous stream (`ahead` is `None`), exclusively accessed by caller.
    let stream = unsafe { &mut *stream };
    let command = command_ref;
    if command.input.is_null()
        && let Some(conv) = stream.convolution.as_mut()
    {
        conv.reset();
    }
    if !command.output.is_null() {
        if let Some(conv) = stream.convolution.as_mut()
            && !command.input.is_null()
        {
            // SAFETY: mono 1024-sample convolution stream; title provides one
            // `BLOCK_SIZE` input block and one `BLOCK_SIZE` output block.
            let (input, output) = unsafe {
                (
                    std::slice::from_raw_parts(command.input, BLOCK_SIZE),
                    std::slice::from_raw_parts_mut(command.output, BLOCK_SIZE),
                )
            };
            conv.process(input, output, command.gains);
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    let status = stream.status.get_mut();
    let next = status.submitted.wrapping_add(1);
    // SAFETY: the status block is read by title code on other threads; the
    // release fence ensures output samples are visible before `completed`.
    unsafe {
        std::ptr::write_volatile(&mut status.submitted, next);
        std::ptr::write_volatile(&mut status.result, S_OK);
        fence(Ordering::Release);
        std::ptr::write_volatile(&mut status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

mod ahead {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Condvar;

    struct Scheduler {
        sched: Mutex<SchedState>,
        cv: Condvar,
    }

    struct SchedState {
        live: Vec<usize>,
        ready: VecDeque<usize>,
    }

    static SCHED: OnceLock<Option<&'static Scheduler>> = OnceLock::new();

    fn scheduler() -> Option<&'static Scheduler> {
        *SCHED.get_or_init(|| {
            let s: &'static Scheduler = Box::leak(Box::new(Scheduler {
                sched: Mutex::new(SchedState {
                    live: Vec::new(),
                    ready: VecDeque::new(),
                }),
                cv: Condvar::new(),
            }));
            std::thread::Builder::new()
                .name("larp-dsp-ahead".into())
                .spawn(move || worker_loop(s))
                .ok()
                .map(|_| s)
        })
    }

    pub(super) fn ensure_worker() -> bool {
        scheduler().is_some()
    }

    pub(super) fn register(addr: usize) {
        let Some(s) = scheduler() else { return };
        let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
        if !st.live.contains(&addr) {
            st.live.push(addr);
        }
    }

    pub(super) fn unregister(addr: usize) {
        let Some(s) = SCHED.get().copied().flatten() else {
            return;
        };
        let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
        st.live.retain(|&x| x != addr);
        st.ready.retain(|&x| x != addr);
    }

    fn schedule(addr: usize) {
        let Some(s) = scheduler() else { return };
        let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
        if st.live.contains(&addr) && !st.ready.contains(&addr) {
            st.ready.push_back(addr);
            s.cv.notify_one();
        }
    }

    pub(super) fn complete_job(state: &mut AheadStream, job: AheadJob, status: *mut Status) {
        // SAFETY: title holds `output` (1024 mono floats) valid until `status.completed`
        // reaches `job.ticket` (or `XDspDeactivate` finishes).
        let output = unsafe { std::slice::from_raw_parts_mut(job.output as *mut f32, BLOCK_SIZE) };
        state.conv.process(&*state.staging_input, output, job.gains);
        fence(Ordering::Release);
        // SAFETY: `status` points into `UnsafeCell<Status>` owned by the live `Stream`.
        unsafe {
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).completed), job.ticket);
        }
    }

    pub(super) fn submit(
        stream: &Stream,
        addr: usize,
        ahead_lock: &Mutex<AheadStream>,
        command: &Command,
    ) -> u32 {
        let status = stream.status.get();
        let mut state = ahead_lock.lock().unwrap_or_else(|e| e.into_inner());
        // If a prior block has not yet been completed by the worker, complete it
        // synchronously first so overlap-save `prev_input` history and `completed`
        // tickets stay strictly ordered.
        if let Some(late) = state.pending.take() {
            complete_job(&mut state, late, status);
        }
        let next = state.submitted.wrapping_add(1);
        state.submitted = next;

        if !command.output.is_null() && !command.input.is_null() {
            // SAFETY: mono 1024-sample input block; copied immediately so the caller
            // may reuse its input buffer as soon as `XDspSubmitCommand` returns.
            let input = unsafe { std::slice::from_raw_parts(command.input, BLOCK_SIZE) };
            state.staging_input.copy_from_slice(input);
            state.pending = Some(AheadJob {
                gains: command.gains,
                output: command.output as usize,
                ticket: next,
            });
            // SAFETY: `status` points into `UnsafeCell<Status>` owned by `stream`.
            unsafe {
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).submitted), next);
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).result), S_OK);
            }
            drop(state);
            schedule(addr);
        } else {
            if command.input.is_null() {
                state.conv.reset();
            }
            if !command.output.is_null() {
                let samples = (stream.frames * stream.channels) as usize;
                // SAFETY: title output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(command.output, 0, samples) };
            }
            // SAFETY: `status` points into `UnsafeCell<Status>` owned by `stream`;
            // any prior pending job was drained above under `ahead_lock`.
            unsafe {
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).submitted), next);
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).result), S_OK);
                fence(Ordering::Release);
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*status).completed), next);
            }
        }
        next
    }

    fn worker_loop(s: &'static Scheduler) {
        #[cfg(windows)]
        let _mmcss = {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
            // SAFETY: below-normal baseline priority unless Pro Audio MMCSS is enabled.
            unsafe { SetThreadPriority(GetCurrentThread(), -1) };
            super::super::audio::sound_threads()
                .then(super::super::audio::sound_class)
                .flatten()
        };
        loop {
            let mut st = s.sched.lock().unwrap_or_else(|e| e.into_inner());
            let addr = loop {
                if let Some(a) = st.ready.pop_front() {
                    break a;
                }
                st = s.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            };
            if !st.live.contains(&addr) {
                continue;
            }
            // SAFETY: `addr` is in `live`; `XDspDeactivate` removes `addr` from `live`
            // first and then locks `stream.ahead`, acquired here before dropping `st`.
            let stream = unsafe { &*(addr as *const Stream) };
            let Some(ahead_lock) = &stream.ahead else {
                continue;
            };
            let mut ahead_state = ahead_lock.lock().unwrap_or_else(|e| e.into_inner());
            drop(st);
            if let Some(job) = ahead_state.pending.take() {
                complete_job(&mut ahead_state, job, stream.status.get());
            }
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
        StreamDesc {
            kind,
            options: 0,
            frames,
            channels,
            ir_floats: ir.len() as u32,
            ir: if ir.is_empty() {
                std::ptr::null()
            } else {
                ir.as_ptr()
            },
        }
    }

    #[test]
    fn convolution_bin_scale_and_gain_ramp() {
        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("mono 1024 convolution");

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&input, &mut output, [0.25, 0.75]);

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                    * IFFT_SCALE
                    * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: got {sample}, expected {expected}"
            );
        }
    }

    #[test]
    fn ir_sentinel_skips_final_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE] = f32::from_bits(IR_SENTINEL);
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("1 valid partition remains");
        assert_eq!(conv.num_partitions, 1);

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![1.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        let mut only_sentinel = vec![0.0f32; FFT_SIZE];
        only_sentinel[0] = f32::from_bits(IR_SENTINEL);
        let empty_desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &only_sentinel);
        assert!(ConvolutionState::from_desc(&empty_desc).is_none());
    }

    /// Encodes a causal `num_partitions * BLOCK_SIZE` time-domain impulse response
    /// into `chad.dll`'s pre-halved frequency-domain partition layout (`HALF_BINS`
    /// interleaved complex bins per partition).
    fn encode_causal_ir(time_ir: &[f32]) -> Vec<f32> {
        assert_eq!(time_ir.len() % BLOCK_SIZE, 0);
        let partitions = time_ir.len() / BLOCK_SIZE;
        let mut ir = vec![0.0f32; partitions * FFT_SIZE];
        for p in 0..partitions {
            let mut re = [0.0f32; FFT_SIZE];
            let mut im = [0.0f32; FFT_SIZE];
            re[..BLOCK_SIZE].copy_from_slice(&time_ir[p * BLOCK_SIZE..(p + 1) * BLOCK_SIZE]);
            fft(&mut re, &mut im, false);
            for b in 0..HALF_BINS {
                ir[p * FFT_SIZE + 2 * b] = 0.5 * re[b];
                ir[p * FFT_SIZE + 2 * b + 1] = 0.5 * im[b];
            }
        }
        ir
    }

    #[test]
    fn spectrum_ring_delays_by_partition() {
        let mut time_ir = vec![0.0f32; 2 * BLOCK_SIZE];
        // Causal 2-tap impulse at the start of partition 1 (delay = 1024..1025 samples, zero Nyquist).
        time_ir[BLOCK_SIZE] = 0.5;
        time_ir[BLOCK_SIZE + 1] = 0.5;
        let ir = encode_causal_ir(&time_ir);

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("2-partition convolution");

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!((output[0] - 0.5).abs() < 1e-5, "got {}", output[0]);
        assert!((output[1] - 0.5).abs() < 1e-5, "got {}", output[1]);
        assert!(output[2..].iter().all(|&s| s.abs() < 1e-5));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        for (kind, channels) in [(CONVOLUTION, 2), (2, 1)] {
            let desc = make_desc(kind, BLOCK_SIZE as u32, channels, &[]);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &desc, &mut status_ptr, &mut stream),
                S_OK
            );
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = BLOCK_SIZE * channels as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output.iter().all(|&s| s == 0.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn fft_roundtrip_and_multi_partition_wrap_match_reference() {
        let mut re = [0.0f32; FFT_SIZE];
        let mut im = [0.0f32; FFT_SIZE];
        let orig_re: [f32; FFT_SIZE] = std::array::from_fn(|i| ((i * 17) as f32 * 0.031).sin());
        let orig_im: [f32; FFT_SIZE] = std::array::from_fn(|i| ((i * 11) as f32 * 0.019).cos() * 0.5);
        re.copy_from_slice(&orig_re);
        im.copy_from_slice(&orig_im);

        fft(&mut re, &mut im, false);
        fft(&mut re, &mut im, true);
        let inv_n = 1.0 / (FFT_SIZE as f32);
        for i in 0..FFT_SIZE {
            let err_re = (re[i] * inv_n - orig_re[i]).abs();
            let err_im = (im[i] * inv_n - orig_im[i]).abs();
            assert!(err_re < 1e-4 && err_im < 1e-4, "roundtrip mismatch at {i}: {err_re}, {err_im}");
        }

        // 3 partitions: process 5 blocks so ring_head wraps completely twice and exercises split_at.
        let partitions = 3usize;
        let ir: Vec<f32> = (0..partitions * FFT_SIZE)
            .map(|i| ((i % 97) as f32 - 48.0) * 0.002)
            .collect();
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("3-partition convolution");

        let mut ref_ring_re = vec![0.0f32; partitions * HALF_BINS];
        let mut ref_ring_im = vec![0.0f32; partitions * HALF_BINS];
        let mut prev_input = [0.0f32; BLOCK_SIZE];
        for step in 0..5usize {
            let input: Vec<f32> = (0..BLOCK_SIZE)
                .map(|i| (((step * BLOCK_SIZE + i) as f32) * 0.07).sin() * 0.5)
                .collect();
            let mut got = vec![0.0f32; BLOCK_SIZE];
            conv.process(&input, &mut got, [0.5, 1.0]);

            let mut x_re = [0.0f32; FFT_SIZE];
            let mut x_im = [0.0f32; FFT_SIZE];
            x_re[..BLOCK_SIZE].copy_from_slice(&prev_input);
            x_re[BLOCK_SIZE..FFT_SIZE].copy_from_slice(&input);
            prev_input.copy_from_slice(&input);
            fft(&mut x_re, &mut x_im, false);
            let head = step % partitions;
            ref_ring_re[head * HALF_BINS..(head + 1) * HALF_BINS].copy_from_slice(&x_re[..HALF_BINS]);
            ref_ring_im[head * HALF_BINS..(head + 1) * HALF_BINS].copy_from_slice(&x_im[..HALF_BINS]);

            x_re.fill(0.0);
            x_im.fill(0.0);
            for k in 0..partitions {
                let slot = (head + partitions - k) % partitions;
                for b in 0..HALF_BINS {
                    let xr = ref_ring_re[slot * HALF_BINS + b];
                    let xi = ref_ring_im[slot * HALF_BINS + b];
                    let ir_re = ir[k * FFT_SIZE + 2 * b];
                    let ir_im = ir[k * FFT_SIZE + 2 * b + 1];
                    x_re[b] += xr * ir_re - xi * ir_im;
                    x_im[b] += xr * ir_im + xi * ir_re;
                }
            }
            for b in 1..HALF_BINS {
                x_re[FFT_SIZE - b] = x_re[b];
                x_im[FFT_SIZE - b] = -x_im[b];
            }
            fft(&mut x_re, &mut x_im, true);
            for i in 0..BLOCK_SIZE {
                let gain = 0.5 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
                let expected = x_re[BLOCK_SIZE + i] * IFFT_SCALE * gain;
                assert!(
                    (got[i] - expected).abs() < 1e-4,
                    "step {step} sample {i}: got {}, expected {expected}",
                    got[i]
                );
            }
        }
    }

    #[test]
    fn silent_blocks_drain_tail_and_match_scalar_reference() {
        let partitions = 6usize;
        let mut ir = vec![0.0f32; partitions * FFT_SIZE];
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let mut next_f32 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ((state & 0xFFFF) as f32 / 32768.0) - 1.0
        };
        for p in 0..partitions {
            let mut time_re = [0.0f32; FFT_SIZE];
            let mut time_im = [0.0f32; FFT_SIZE];
            for s in &mut time_re[..BLOCK_SIZE] {
                *s = next_f32() * 0.25;
            }
            fft(&mut time_re, &mut time_im, false);
            for b in 0..HALF_BINS {
                ir[p * FFT_SIZE + 2 * b] = time_re[b];
                ir[p * FFT_SIZE + 2 * b + 1] = time_im[b];
            }
        }
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("convolution state");

        let zeros = [0.0f32; BLOCK_SIZE];
        let mut active = [0.0f32; BLOCK_SIZE];
        for s in &mut active {
            *s = next_f32();
        }
        let mut out = [0.0f32; BLOCK_SIZE];

        // Leading silent block fast path.
        conv.process(&zeros, &mut out, [0.5, 1.0]);
        assert_eq!(conv.nonzero_count, 0);
        assert!(out.iter().all(|&x| x == 0.0));

        // Active block followed by `partitions + 2` silent blocks to drain overlap-save tail.
        let mut ref_ring_re = vec![0.0f32; partitions * HALF_BINS];
        let mut ref_ring_im = vec![0.0f32; partitions * HALF_BINS];
        let mut prev_inp = [0.0f32; BLOCK_SIZE];
        for step in 0..(partitions + 3) {
            let inp = if step == 0 { &active } else { &zeros };
            conv.process(inp, &mut out, [0.5, 1.0]);

            let mut x_re = [0.0f32; FFT_SIZE];
            let mut x_im = [0.0f32; FFT_SIZE];
            x_re[..BLOCK_SIZE].copy_from_slice(&prev_inp);
            x_re[BLOCK_SIZE..FFT_SIZE].copy_from_slice(inp);
            prev_inp.copy_from_slice(inp);
            fft(&mut x_re, &mut x_im, false);
            let head = (step + 1) % partitions;
            ref_ring_re[head * HALF_BINS..(head + 1) * HALF_BINS].copy_from_slice(&x_re[..HALF_BINS]);
            ref_ring_im[head * HALF_BINS..(head + 1) * HALF_BINS].copy_from_slice(&x_im[..HALF_BINS]);

            x_re.fill(0.0);
            x_im.fill(0.0);
            for k in 0..partitions {
                let slot = (head + partitions - k) % partitions;
                for b in 0..HALF_BINS {
                    let xr = ref_ring_re[slot * HALF_BINS + b];
                    let xi = ref_ring_im[slot * HALF_BINS + b];
                    let hr = ir[k * FFT_SIZE + 2 * b];
                    let hi = ir[k * FFT_SIZE + 2 * b + 1];
                    x_re[b] += xr * hr - xi * hi;
                    x_im[b] += xr * hi + xi * hr;
                }
            }
            for b in 1..HALF_BINS {
                x_re[FFT_SIZE - b] = x_re[b];
                x_im[FFT_SIZE - b] = -x_im[b];
            }
            fft(&mut x_re, &mut x_im, true);
            for i in 0..BLOCK_SIZE {
                let gain = 0.5 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
                let expected = x_re[BLOCK_SIZE + i] * IFFT_SCALE * gain;
                assert!(
                    (out[i] - expected).abs() < 1e-4,
                    "step {step} sample {i}: got {}, expected {expected}",
                    out[i]
                );
            }
        }
        assert_eq!(conv.nonzero_count, 0);
        assert!(out.iter().all(|&x| x == 0.0));
    }

    #[test]
    fn overlap_save_matches_direct_linear_convolution_across_block_boundaries() {
        let partitions = 3usize;
        let ir_len = partitions * BLOCK_SIZE;
        let mut raw_ir = vec![0.0f32; ir_len];
        // Smooth multi-tap decaying impulse response; consecutive pair averaging removes Nyquist
        // energy so the 1024-bin `chad.dll` representation is exact.
        for i in 0..(ir_len - 1) {
            let decay = (-2.5 * (i as f32) / (ir_len as f32)).exp();
            let tap = ((i as f32 * 0.137).sin() + 0.4 * (i as f32 * 0.043).cos()) * 0.02 * decay;
            raw_ir[i] += 0.5 * tap;
            raw_ir[i + 1] += 0.5 * tap;
        }
        let ir = encode_causal_ir(&raw_ir);
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("3-partition overlap-save");

        let blocks = 5usize;
        let total = blocks * BLOCK_SIZE;
        let signal: Vec<f32> = (0..total)
            .map(|t| {
                let tf = t as f32;
                let wave = 0.4 * (tf * 0.061).sin() + 0.25 * (tf * 0.173).cos();
                // Sharp impulses straddling the 1024-sample block boundary.
                let spike = if matches!(t, 0 | 511 | 1020 | 1023 | 1024 | 2047 | 2048) {
                    0.75
                } else {
                    0.0
                };
                wave + spike
            })
            .collect();

        let mut got = vec![0.0f32; total];
        for b in 0..blocks {
            conv.process(
                &signal[b * BLOCK_SIZE..(b + 1) * BLOCK_SIZE],
                &mut got[b * BLOCK_SIZE..(b + 1) * BLOCK_SIZE],
                [1.0, 1.0],
            );
        }

        for t in 0..total {
            let max_tau = t.min(ir_len - 1);
            let mut expected = 0.0f32;
            for tau in 0..=max_tau {
                expected += raw_ir[tau] * signal[t - tau];
            }
            let diff = (got[t] - expected).abs();
            assert!(
                diff < 1e-4,
                "linear convolution mismatch at sample {t} (block {}, offset {}): got {}, expected {expected} (diff {diff})",
                t / BLOCK_SIZE,
                t % BLOCK_SIZE,
                got[t],
            );
        }
    }

    #[test]
    fn silence_crossing_preserves_prev_input_history_and_resets_cleanly() {
        let mut time_ir = vec![0.0f32; BLOCK_SIZE];
        // Causal 2-tap response at delay 3..=4 (zero Nyquist).
        time_ir[3] = 0.5;
        time_ir[4] = 0.5;
        let ir = encode_causal_ir(&time_ir);
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("1-partition overlap-save");

        let mut block0 = [0.0f32; BLOCK_SIZE];
        // Impulse at sample 1020: echo lands at t = 1023 (end of block 0) and t = 1024 (start of silent block 1).
        block0[BLOCK_SIZE - 4] = 1.0;
        let zeros = [0.0f32; BLOCK_SIZE];
        let mut out0 = [0.0f32; BLOCK_SIZE];
        let mut out1 = [0.0f32; BLOCK_SIZE];
        let mut out2 = [1.0f32; BLOCK_SIZE];

        conv.process(&block0, &mut out0, [1.0, 1.0]);
        for (i, &s) in out0.iter().enumerate() {
            let expected = if i == BLOCK_SIZE - 1 { 0.5 } else { 0.0 };
            assert!((s - expected).abs() < 1e-5, "block0[{i}]: got {s}, expected {expected}");
        }

        // Block 1 input is all zeros, but `prev_input` still carries sample 1020 across the boundary.
        conv.process(&zeros, &mut out1, [1.0, 1.0]);
        for (i, &s) in out1.iter().enumerate() {
            let expected = if i == 0 { 0.5 } else { 0.0 };
            assert!((s - expected).abs() < 1e-5, "block1[{i}]: got {s}, expected {expected}");
        }

        // Block 2 has both `prev_silent` and `curr_silent`: fast path clears ring and outputs exact silence.
        conv.process(&zeros, &mut out2, [1.0, 1.0]);
        assert_eq!(conv.nonzero_count, 0);
        assert!(conv.prev_silent);
        assert!(out2.iter().all(|&s| s == 0.0));

        // Reset clears `prev_input` so an active block before a reset never leaks across stream/IR reset.
        conv.process(&block0, &mut out0, [1.0, 1.0]);
        assert!(!conv.prev_silent);
        conv.reset();
        assert!(conv.prev_silent);
        conv.process(&zeros, &mut out1, [1.0, 1.0]);
        assert!(out1.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn dsp_ahead_preserves_overlap_save_history_late_fallback_and_teardown_parity() {
        assert!(!parse_dsp_ahead(None));
        assert!(!parse_dsp_ahead(Some("")));
        assert!(!parse_dsp_ahead(Some("0")));
        assert!(parse_dsp_ahead(Some("1")));
        assert!(parse_dsp_ahead(Some(" true ")));

        let partitions = 2usize;
        let ir_len = partitions * BLOCK_SIZE;
        let mut raw_ir = vec![0.0f32; ir_len];
        for i in 0..(ir_len - 1) {
            let tap = ((i as f32 * 0.11).sin()) * 0.015 * (-2.0 * i as f32 / ir_len as f32).exp();
            raw_ir[i] += 0.5 * tap;
            raw_ir[i + 1] += 0.5 * tap;
        }
        let ir = encode_causal_ir(&raw_ir);

        let run_stream = |ahead: bool| -> Vec<f32> {
            let mut dsp_mem = vec![0u8; 0x1_0000];
            let mut dsp = std::ptr::null_mut();
            assert_eq!(
                XDspConnectWithMaximumStreamLimit(
                    dsp_mem.as_mut_ptr().cast(),
                    dsp_mem.len() as u32,
                    2,
                    4,
                    2,
                    &mut dsp,
                ),
                S_OK
            );
            let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                activate_with_mode(dsp, &desc, &mut status_ptr, &mut stream, ahead),
                S_OK
            );

            let blocks = 6usize;
            let mut outputs = vec![vec![99.0f32; BLOCK_SIZE]; blocks];
            // Single reusable input buffer overwritten immediately after every submit to prove
            // `staging_input` snapshot safety when `ahead = true`.
            let mut reusable_in = [0.0f32; BLOCK_SIZE];

            for (b, out_buf) in outputs.iter_mut().enumerate() {
                let null_input = b == 4;
                if !null_input {
                    if b == 2 {
                        // Silence-crossing block after active blocks 0 and 1.
                        reusable_in.fill(0.0);
                    } else {
                        for (i, s) in reusable_in.iter_mut().enumerate() {
                            *s = (((b * BLOCK_SIZE + i) as f32) * 0.053).sin() * 0.6;
                        }
                    }
                }
                let cmd = Command {
                    gains: [0.4, 0.9],
                    input: if null_input {
                        std::ptr::null()
                    } else {
                        reusable_in.as_ptr()
                    },
                    output: out_buf.as_mut_ptr(),
                    reserved: 0,
                };
                let mut ticket = 0u32;
                assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
                assert_eq!(ticket, (b + 1) as u32);
                // Clobber caller input immediately after submit returns.
                reusable_in.fill(-7.0);

                // Alternate between letting the background worker finish and firing back-to-back
                // submits (which exercises late-submit synchronous drainage).
                if b == 0 {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    // SAFETY: `status_ptr` remains live until `XDspDeactivate`.
                    while unsafe { std::ptr::read_volatile(&raw const (*status_ptr).completed) }
                        < ticket
                    {
                        assert!(std::time::Instant::now() < deadline, "DSP worker timed out");
                        std::thread::yield_now();
                    }
                }
            }

            // Deactivate immediately after block 5 so teardown drains/flushes any pending job.
            assert_eq!(XDspDeactivate(stream), S_OK);
            assert_eq!(XDspDisconnect(dsp), S_OK);
            outputs.into_iter().flatten().collect()
        };

        let sync_out = run_stream(false);
        let ahead_out = run_stream(true);
        assert_eq!(sync_out.len(), ahead_out.len());
        for (i, (a, b)) in sync_out.iter().zip(&ahead_out).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "DSP sample {i} differed between sync and ahead: {a} vs {b}"
            );
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn dsp_convolution_1024_r2c_vs_2048_reference_bench() {
        for partitions in [1usize, 8, 32] {
            let mut ir = vec![0.0f32; partitions * FFT_SIZE];
            for (i, x) in ir.iter_mut().enumerate() {
                *x = ((i % 97) as f32 - 48.0) * 0.001;
            }
            let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut conv = ConvolutionState::from_desc(&desc).unwrap();
            let input: Vec<f32> = (0..BLOCK_SIZE).map(|i| (i as f32 * 0.05).sin()).collect();
            let mut out = vec![0.0f32; BLOCK_SIZE];
            for _ in 0..10 {
                conv.process(&input, &mut out, [0.5, 1.0]);
            }
            let rounds = 400;
            let t0 = std::time::Instant::now();
            for _ in 0..rounds {
                conv.process(&input, &mut out, [0.5, 1.0]);
                std::hint::black_box(&out);
            }
            let us_new = t0.elapsed().as_secs_f64() * 1e6 / rounds as f64;

            let mut re = [0.0f32; FFT_SIZE];
            let mut im = [0.0f32; FFT_SIZE];
            let t1 = std::time::Instant::now();
            for _ in 0..rounds {
                re[..BLOCK_SIZE].copy_from_slice(&input);
                re[BLOCK_SIZE..].copy_from_slice(&input);
                im.fill(0.0);
                fft(&mut re, &mut im, false);
                cmul_set(&mut re[..HALF_BINS], &mut im[..HALF_BINS], &conv.ring_re[..HALF_BINS], &conv.ring_im[..HALF_BINS], &conv.ir_re[..HALF_BINS], &conv.ir_im[..HALF_BINS]);
                for k in 1..partitions {
                    let off = k * HALF_BINS;
                    cmul_acc(&mut re[..HALF_BINS], &mut im[..HALF_BINS], &conv.ring_re[..HALF_BINS], &conv.ring_im[..HALF_BINS], &conv.ir_re[off..off+HALF_BINS], &conv.ir_im[off..off+HALF_BINS]);
                }
                fft(&mut re, &mut im, true);
                std::hint::black_box(&re);
            }
            let us_old = t1.elapsed().as_secs_f64() * 1e6 / rounds as f64;
            println!("DSP_BENCH partitions={partitions}: old_2048_us={us_old:.2} new_1024_r2c_us={us_new:.2} speedup={:.2}x", us_old / us_new);
        }
    }
}
