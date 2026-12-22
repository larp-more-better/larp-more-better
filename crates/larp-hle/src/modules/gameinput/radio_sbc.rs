//! Adapted from DSZ for EvoFox. Dual channel, loudness allocation, bitpool 25. See DSZ-LICENSE and SoundLink-LICENSE.
//! Ported from DS4 Sound Link's `DualShock4SbcEncoder.cs`, `SbcBitStream.cs`
//! and `SbcEncoderTables.cs` (https://github.com/abh1shekbana/DS4-Sound-Link,
//! by abh1shekbana), which follow the Bluetooth A2DP SBC specification.
//! Copyright (c) 2026 ControllerAudioSwitcher Contributors, MIT License; the
//! full notice is in `crates/ds-proto/DS4-Sound-Link-LICENSE`. The arithmetic
//! is kept step for step, so a frame comes out byte for byte the same as
//! theirs (the tests pin frames their encoder produced).

/// Encoded frame length.
pub const FRAME_LEN: usize = 112;
/// Stereo frames of PCM per SBC frame.
pub const SAMPLES: usize = 128;

const CHANNELS: usize = 2;
const SUBBANDS: usize = 8;
const BLOCKS: usize = 16;
const BITPOOL: i32 = 25;
const HISTORY: usize = 80;
/// 32 kHz, 16 blocks, dual channel, loudness, 8 subbands.
const CONFIG: u8 = 0x75;

/// Analysis window, A2DP SBC specification, 8 subbands.
const PROTOTYPE8: [f64; HISTORY] = [
    0.00000000e+00,
    1.56575398e-04,
    3.43256425e-04,
    5.54620202e-04,
    8.23919506e-04,
    1.13992507e-03,
    1.47640169e-03,
    1.78371725e-03,
    2.01182542e-03,
    2.10371989e-03,
    1.99454554e-03,
    1.61656283e-03,
    9.02154502e-04,
    -1.78805361e-04,
    -1.64973098e-03,
    -3.49717454e-03,
    5.65949473e-03,
    8.02941163e-03,
    1.04584443e-02,
    1.27472335e-02,
    1.46525263e-02,
    1.59045603e-02,
    1.62208471e-02,
    1.53184106e-02,
    1.29371806e-02,
    8.85757540e-03,
    2.92408442e-03,
    -4.91578024e-03,
    -1.46404076e-02,
    -2.61098752e-02,
    -3.90751381e-02,
    -5.31873032e-02,
    6.79989431e-02,
    8.29847578e-02,
    9.75753918e-02,
    1.11196689e-01,
    1.23264548e-01,
    1.33264415e-01,
    1.40753505e-01,
    1.45389847e-01,
    1.46955068e-01,
    1.45389847e-01,
    1.40753505e-01,
    1.33264415e-01,
    1.23264548e-01,
    1.11196689e-01,
    9.75753918e-02,
    8.29847578e-02,
    -6.79989431e-02,
    -5.31873032e-02,
    -3.90751381e-02,
    -2.61098752e-02,
    -1.46404076e-02,
    -4.91578024e-03,
    2.92408442e-03,
    8.85757540e-03,
    1.29371806e-02,
    1.53184106e-02,
    1.62208471e-02,
    1.59045603e-02,
    1.46525263e-02,
    1.27472335e-02,
    1.04584443e-02,
    8.02941163e-03,
    -5.65949473e-03,
    -3.49717454e-03,
    -1.64973098e-03,
    -1.78805361e-04,
    9.02154502e-04,
    1.61656283e-03,
    1.99454554e-03,
    2.10371989e-03,
    2.01182542e-03,
    1.78371725e-03,
    1.47640169e-03,
    1.13992507e-03,
    8.23919506e-04,
    5.54620202e-04,
    3.43256425e-04,
    1.56575398e-04,
];

pub struct Encoder {
    matrix: Box<[[f64; HISTORY]; SUBBANDS]>,
    history: [[f64; HISTORY]; CHANNELS],
    samples: [[f64; SAMPLES]; CHANNELS],
    scale: [[i32; SUBBANDS]; CHANNELS],
    bits: [[i32; SUBBANDS]; CHANNELS],
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    pub fn new() -> Encoder {
        let mut matrix = Box::new([[0f64; HISTORY]; SUBBANDS]);
        for (band, row) in matrix.iter_mut().enumerate() {
            for (tap, m) in row.iter_mut().enumerate() {
                let sign = if (tap / 16) & 1 == 0 { 1.0 } else { -1.0 };
                let prototype = PROTOTYPE8[tap] * sign;
                *m = prototype
                    * ((band as f64 + 0.5)
                        * (tap as f64 - SUBBANDS as f64 / 2.0)
                        * std::f64::consts::PI
                        / SUBBANDS as f64)
                        .cos();
            }
        }
        Encoder {
            matrix,
            history: [[0.0; HISTORY]; CHANNELS],
            samples: [[0.0; SAMPLES]; CHANNELS],
            scale: [[0; SUBBANDS]; CHANNELS],
            bits: [[0; SUBBANDS]; CHANNELS],
        }
    }

    /// Forget the filter history, for a new stream.
    pub fn reset(&mut self) {
        self.history = [[0.0; HISTORY]; CHANNELS];
        self.samples = [[0.0; SAMPLES]; CHANNELS];
    }

    /// Encode 128 stereo frames into one SBC frame.
    pub fn encode(
        &mut self,
        left: &[i16; SAMPLES],
        right: &[i16; SAMPLES],
        out: &mut [u8; FRAME_LEN],
    ) {
        self.analyze(0, left);
        self.analyze(1, right);

        self.scale_factors();
        self.allocate();
        self.write(out);
    }

    fn analyze(&mut self, ch: usize, pcm: &[i16; SAMPLES]) {
        let history = &mut self.history[ch];
        let out = &mut self.samples[ch];
        for block in 0..BLOCKS {
            let at = block * SUBBANDS;
            history.copy_within(0..HISTORY - SUBBANDS, SUBBANDS);
            for s in 0..SUBBANDS {
                history[SUBBANDS - 1 - s] = pcm[at + s] as f64;
            }
            for band in 0..SUBBANDS {
                let mut v = 0.0;
                for tap in 0..HISTORY {
                    v += self.matrix[band][tap] * history[tap];
                }
                out[at + band] = v;
            }
        }
    }

    fn scale_factors(&mut self) {
        for ch in 0..CHANNELS {
            for band in 0..SUBBANDS {
                let mut m = 0f64;
                for block in 0..BLOCKS {
                    m = m.max(self.samples[ch][block * SUBBANDS + band].abs());
                }
                self.scale[ch][band] = scale_factor(m);
            }
        }
    }

    fn allocate(&mut self) {
        for ch in 0..2 {
            let offset = [-3, 0, 0, 0, 0, 0, 1, 2];
            let mut needs = [0i32; 8];
            for i in 0..8 {
                let sc = self.scale[ch][i];
                let loud = sc - offset[i];
                needs[i] = if sc == 0 {
                    -5
                } else if loud > 0 {
                    loud / 2
                } else {
                    loud
                };
            }
            let mut slice = needs.iter().copied().max().unwrap().max(0) + 1;
            let mut count = 0;
            let mut next = 0;
            loop {
                slice -= 1;
                count += next;
                next = 0;
                for &v in &needs {
                    if v > slice + 1 && v < slice + 16 {
                        next += 1
                    } else if v == slice + 1 {
                        next += 2
                    }
                }
                if count + next >= BITPOOL {
                    break;
                }
            }
            if count + next == BITPOOL {
                count += next;
                slice -= 1;
            }
            let bits = &mut self.bits[ch];
            for i in 0..8 {
                bits[i] = if needs[i] < slice + 2 {
                    0
                } else {
                    (needs[i] - slice).min(16)
                };
            }
            for i in 0..8 {
                if count >= BITPOOL {
                    break;
                }
                if (2..16).contains(&bits[i]) {
                    bits[i] += 1;
                    count += 1;
                } else if needs[i] == slice + 1 && count + 1 < BITPOOL {
                    bits[i] = 2;
                    count += 2;
                }
            }
            for b in bits {
                if count >= BITPOOL {
                    break;
                }
                if *b < 16 {
                    *b += 1;
                    count += 1;
                }
            }
        }
    }

    fn write(&self, out: &mut [u8; FRAME_LEN]) {
        out.fill(0);
        let mut w = BitWriter { buf: out, bit: 0 };
        w.put(0x9C, 8);
        w.put(CONFIG as u32, 8);
        w.put(BITPOOL as u32, 8);
        w.put(0, 8);
        for ch in 0..CHANNELS {
            for band in 0..SUBBANDS {
                w.put(self.scale[ch][band] as u32, 4);
            }
        }
        for block in 0..BLOCKS {
            for ch in 0..CHANNELS {
                for band in 0..SUBBANDS {
                    let bits = self.bits[ch][band];
                    if bits == 0 {
                        continue;
                    }
                    let levels = (1u32 << bits) - 1;
                    let limit = (1i32 << (self.scale[ch][band] + 1)) as f64;
                    let normalized = self.samples[ch][block * SUBBANDS + band] / limit;
                    let q = ((normalized + 1.0) * levels as f64 * 0.5) as i64;
                    w.put(q.clamp(0, levels as i64) as u32, bits as u32);
                }
            }
        }
        out[3] = header_crc(out);
    }
}

fn scale_factor(max: f64) -> i32 {
    let mut f = 0;
    while f < 15 && (1i32 << (f + 1)) as f64 <= max {
        f += 1;
    }
    f
}

/// MSB-first bit writer. The frame is sized for exactly the bits written.
struct BitWriter<'a> {
    buf: &'a mut [u8; FRAME_LEN],
    bit: usize,
}

impl BitWriter<'_> {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            let at = self.bit / 8;
            if at >= FRAME_LEN {
                return;
            }
            if (value >> i) & 1 != 0 {
                self.buf[at] |= 0x80 >> (self.bit % 8);
            }
            self.bit += 1;
        }
    }
}

/// CRC-8 (poly 0x1D, init 0x0F) over header bytes 1-2 and the
/// scale factor bits, bytes 4..=11.
fn header_crc(frame: &[u8; FRAME_LEN]) -> u8 {
    let mut crc = 0x0Fu8;
    for &b in [frame[1], frame[2]].iter().chain(&frame[4..=11]) {
        for shift in (0..8).rev() {
            let high = ((b >> shift) & 1) ^ (crc >> 7) != 0;
            crc <<= 1;
            if high {
                crc ^= 0x1D;
            }
        }
    }
    crc
}
