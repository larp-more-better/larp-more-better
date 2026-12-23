//! The pictures behind the credits at the end of the game, on a wide screen.
//!
//! They are one interface movie (`credits.gfx`, its clip
//! `startup.credits.BackgroundAnimation`): a colour gradient over a 16:9
//! screen and, over it, a picture that drifts up or down. The title puts it
//! at the screen's left edge at its own size, so on a wider screen it covers
//! the left of it and leaves the right plain.
//!
//! As the title opens that movie it is given one made from it instead, in
//! memory, with the gradients as wide as the screen and the pictures where
//! they belong there: one that runs off a side of the screen still does, the
//! rest keep the free room beside them in proportion. Everything else in the
//! movie, its timing with it, is passed on as it is; a movie that is not
//! this very one is not touched.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// The call that reads a movie's header, and what it calls: (the loader's
/// stream, the movie's file, two more), true when it is a movie.
const OPEN_SITE: usize = 0x0588_8789;
const OPEN: usize = 0x01b9_3640;

/// The movie: its length and a hash of its bytes ([`hash`]).
const LENGTH: usize = 49685;
const HASH: u64 = 0xed68_6552_ee51_5666;

/// Its width and height, in the movie's units (twentieths of a point).
const WIDTH: i32 = 2560 * 20;
const HEIGHT: i32 = 1440 * 20;

/// Its shapes: the gradients, and the pictures with the place each has
/// beside the middle (0: at the left side, 1: at the right one) and whether
/// its left column carries on to the screen's left side (a city's sea).
const GRADIENTS: [u16; 5] = [1, 5, 8, 13, 16];
const PICTURES: [(u16, f32, bool); 6] = [
    (3, 0.859, false),
    (7, 1.0, false),
    (10, 0.99, false),
    (12, 0.0, false),
    (15, 1.0, true),
    (18, 1.0, false),
];

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The screen's width over its height (f32 bits).
static ASPECT: AtomicU32 = AtomicU32::new(0);

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..count {
            let byte = *self.bytes.get(self.at / 8)?;
            v = v << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(v)
    }
    fn signed(&mut self, count: u32) -> Option<i32> {
        let v = self.take(count)?;
        Some(if count == 0 {
            0
        } else {
            (v << (32 - count)) as i32 >> (32 - count)
        })
    }
    fn align(&mut self) {
        self.at = self.at.next_multiple_of(8);
    }
    fn byte(&mut self) -> Option<u8> {
        self.take(8).map(|b| b as u8)
    }
}

#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    used: usize,
}

impl Out {
    fn put(&mut self, v: u32, count: u32) {
        for i in (0..count).rev() {
            if self.used % 8 == 0 {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((v >> i & 1) as u8) << (7 - self.used % 8);
            self.used += 1;
        }
    }
    fn align(&mut self) {
        self.used = self.used.next_multiple_of(8);
    }
    fn byte(&mut self, b: u8) {
        self.put(u32::from(b), 8);
    }
}

/// The bits it takes to write them all signed.
fn bits_for(values: &[i32]) -> u32 {
    values
        .iter()
        .map(|&v| 33 - (if v < 0 { !v } else { v }).leading_zeros())
        .max()
        .unwrap_or(1)
}

/// What becomes of a shape: where a point's x goes, and by how much its
/// fills move.
struct Change<'a> {
    x: &'a dyn Fn(i32) -> i32,
    fill: i32,
}

fn copy_matrix(from: &mut Bits, to: &mut Out, right: i32) -> Option<()> {
    for _ in 0..2 {
        let has = from.take(1)?;
        to.put(has, 1);
        if has == 1 {
            let n = from.take(5)?;
            to.put(n, 5);
            for _ in 0..2 {
                to.put(from.take(n)?, n);
            }
        }
    }
    let n = from.take(5)?;
    let (x, y) = (from.signed(n)? + right, from.signed(n)?);
    from.align();
    let n = bits_for(&[x, y]);
    to.put(n, 5);
    to.put(x as u32, n);
    to.put(y as u32, n);
    to.align();
    Some(())
}

/// A `DefineShape` tag's body, changed. `None` where it has what these
/// shapes do not.
fn change_shape(body: &[u8], change: &Change) -> Option<Vec<u8>> {
    let (mut from, mut to) = (Bits { bytes: body, at: 0 }, Out::default());
    for _ in 0..2 {
        to.byte(from.byte()?);
    }
    let n = from.take(5)?;
    let bounds = [
        from.signed(n)?,
        from.signed(n)?,
        from.signed(n)?,
        from.signed(n)?,
    ];
    from.align();
    let bounds = [
        (change.x)(bounds[0]),
        (change.x)(bounds[1]),
        bounds[2],
        bounds[3],
    ];
    let n = bits_for(&bounds);
    to.put(n, 5);
    for v in bounds {
        to.put(v as u32, n);
    }
    to.align();
    let fills = from.byte()?;
    to.byte(fills);
    for _ in 0..fills {
        let kind = from.byte()?;
        to.byte(kind);
        match kind {
            0x10 => {
                copy_matrix(&mut from, &mut to, change.fill)?;
                let stops = from.byte()?;
                to.byte(stops);
                for _ in 0..u32::from(stops & 15) * 4 {
                    to.byte(from.byte()?);
                }
            }
            0x40..=0x43 => {
                to.byte(from.byte()?);
                to.byte(from.byte()?);
                copy_matrix(&mut from, &mut to, change.fill)?;
            }
            _ => return None,
        }
    }
    if from.byte()? != 0 {
        return None; // lines
    }
    to.byte(0);
    let (fill, line) = (from.take(4)?, from.take(4)?);
    to.put(fill, 4);
    to.put(line, 4);
    let mut pen = [0, 0];
    let mut drawn = [0, 0];
    loop {
        if from.take(1)? == 0 {
            let flags = from.take(5)?;
            if flags == 0 {
                to.put(0, 6);
                to.align();
                return Some(to.bytes);
            }
            if flags & 16 != 0 {
                return None; // new styles
            }
            to.put(flags, 6);
            if flags & 1 != 0 {
                let n = from.take(5)?;
                pen = [from.signed(n)?, from.signed(n)?];
                drawn = [(change.x)(pen[0]), pen[1]];
                let n = bits_for(&drawn);
                to.put(n, 5);
                to.put(drawn[0] as u32, n);
                to.put(drawn[1] as u32, n);
            }
            for (flag, bits) in [(2, fill), (4, fill), (8, line)] {
                if flags & flag != 0 {
                    to.put(from.take(bits)?, bits);
                }
            }
            continue;
        }
        if from.take(1)? == 0 {
            return None; // a curve
        }
        let n = from.take(4)? + 2;
        let (dx, dy) = if from.take(1)? == 1 {
            (from.signed(n)?, from.signed(n)?)
        } else if from.take(1)? == 1 {
            (0, from.signed(n)?)
        } else {
            (from.signed(n)?, 0)
        };
        pen = [pen[0] + dx, pen[1] + dy];
        let end = [(change.x)(pen[0]), pen[1]];
        // An edge reaches 17 bits; a longer one is written as several.
        const REACH: i32 = 0xffff;
        let [dx, dy] = [end[0] - drawn[0], end[1] - drawn[1]];
        let parts = (dx.abs().max(dy.abs()) / REACH) + 1;
        for i in 0..parts {
            let share = |d: i32| {
                (i64::from(d) * i64::from(i + 1) / i64::from(parts)
                    - i64::from(d) * i64::from(i) / i64::from(parts)) as i32
            };
            let step = [share(dx), share(dy)];
            let n = bits_for(&step).max(2);
            to.put(0b11, 2);
            to.put(n - 2, 4);
            to.put(1, 1);
            to.put(step[0] as u32, n);
            to.put(step[1] as u32, n);
        }
        drawn = end;
    }
}

/// The movie for a screen of this shape, from the title's.
fn widened(movie: &[u8], aspect: f32) -> Option<Vec<u8>> {
    let wide = (HEIGHT as f32 * aspect).round() as i32;
    let room = wide - WIDTH;
    if room <= 0 || movie.get(..3)? != b"GFX" {
        return None;
    }
    // Its frame's size, rate and count.
    let mut at = {
        let mut bits = Bits {
            bytes: movie,
            at: 64,
        };
        let n = bits.take(5)?;
        bits.at += 4 * n as usize;
        bits.align();
        bits.at / 8 + 4
    };
    let mut out = movie[..at].to_vec();
    let mut changed = 0;
    while at < movie.len() {
        let head = u16::from_le_bytes(movie.get(at..at + 2)?.try_into().ok()?);
        let (tag, short) = (head >> 6, head & 63);
        let (from, length) = if short == 63 {
            (
                at + 6,
                u32::from_le_bytes(movie.get(at + 2..at + 6)?.try_into().ok()?) as usize,
            )
        } else {
            (at + 2, usize::from(short))
        };
        let body = movie.get(from..from + length)?;
        let shape = (tag == 2).then(|| u16::from_le_bytes([body[0], body[1]]));
        let new = if shape.is_some_and(|id| GRADIENTS.contains(&id)) {
            let x = |x: i32| if x > WIDTH / 2 { x + room } else { x };
            Some(change_shape(
                body,
                &Change {
                    x: &x,
                    fill: room / 2,
                },
            )?)
        } else if let Some(&(_, place, carries_on)) = PICTURES.iter().find(|p| Some(p.0) == shape) {
            let right = (room as f32 * place).round() as i32;
            let first = shape_left(body)?;
            let x = |x: i32| {
                if carries_on && x == first {
                    x
                } else {
                    x + right
                }
            };
            Some(change_shape(body, &Change { x: &x, fill: right })?)
        } else {
            None
        };
        match new {
            Some(new) => {
                out.extend_from_slice(&(tag << 6 | 63).to_le_bytes());
                out.extend_from_slice(&u32::try_from(new.len()).ok()?.to_le_bytes());
                out.extend_from_slice(&new);
                changed += 1;
            }
            None => out.extend_from_slice(&movie[at..from + length]),
        }
        at = from + length;
    }
    let length = u32::try_from(out.len()).ok()?;
    out[4..8].copy_from_slice(&length.to_le_bytes());
    (changed == GRADIENTS.len() + PICTURES.len()).then_some(out)
}

/// The left side of a shape's bounds.
fn shape_left(body: &[u8]) -> Option<i32> {
    let mut bits = Bits {
        bytes: body,
        at: 16,
    };
    let n = bits.take(5)?;
    bits.signed(n)
}

/// A file of the title's interface library that is in memory: its functions,
/// the count of those who hold it, and what it holds. It is never freed (the
/// movie is opened once a run or so): the count starts with one of ours.
#[repr(C)]
struct File {
    functions: *const [usize; 24],
    holders: i32,
    at: i32,
    bytes: &'static [u8],
}

mod file {
    use super::File;

    /// (what it was freed of: nothing)
    pub extern "system" fn free(_: *mut File, _: u32) {}
    pub extern "system" fn path(_: *mut File) -> *const u8 {
        c"credits.gfx".as_ptr().cast()
    }
    pub extern "system" fn yes(_: *mut File) -> bool {
        true
    }
    pub extern "system" fn no(_: *mut File) -> bool {
        false
    }
    pub extern "system" fn none(_: *mut File) -> i32 {
        0
    }
    pub extern "system" fn nothing(_: *mut File, _: usize, _: i32) -> i32 {
        -1
    }
    // SAFETY (all below): the title hands the object back to its functions,
    // and uses a file on one thread at a time.
    pub extern "system" fn tell(f: *mut File) -> i32 {
        unsafe { (*f).at }
    }
    pub extern "system" fn tell_long(f: *mut File) -> i64 {
        i64::from(tell(f))
    }
    pub extern "system" fn length(f: *mut File) -> i32 {
        let bytes = unsafe { (*f).bytes };
        bytes.len() as i32
    }
    pub extern "system" fn length_long(f: *mut File) -> i64 {
        i64::from(length(f))
    }
    pub extern "system" fn left(f: *mut File) -> i32 {
        length(f) - tell(f)
    }
    pub extern "system" fn read(f: *mut File, to: *mut u8, count: i32) -> i32 {
        let count = count.clamp(0, left(f));
        unsafe {
            let (bytes, at) = ((*f).bytes, (*f).at as usize);
            std::ptr::copy_nonoverlapping(
                bytes[at..at + count as usize].as_ptr(),
                to,
                count as usize,
            );
            (*f).at += count;
        }
        count
    }
    pub extern "system" fn skip(f: *mut File, count: i32) -> i32 {
        let count = count.clamp(-tell(f), left(f));
        unsafe { (*f).at += count };
        count
    }
    pub extern "system" fn seek_long(f: *mut File, to: i64, from: i32) -> i64 {
        let from = match from {
            0 => 0,
            1 => tell_long(f),
            _ => length_long(f),
        };
        unsafe { (*f).at = (from + to).clamp(0, length_long(f)) as i32 };
        tell_long(f)
    }
    pub extern "system" fn seek(f: *mut File, to: i32, from: i32) -> i32 {
        seek_long(f, i64::from(to), from) as i32
    }
}

/// The functions a file has, in their order.
fn functions() -> &'static [usize; 24] {
    static ALL: std::sync::OnceLock<[usize; 24]> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut all = [file::none as *const () as usize; 24];
        let known = [
            file::free as *const () as usize,
            file::path as *const () as usize,
            file::yes as *const () as usize, // is it open
            file::no as *const () as usize,  // may it be written
            file::tell as *const () as usize,
            file::tell_long as *const () as usize,
            file::length as *const () as usize,
            file::length_long as *const () as usize,
            file::none as *const () as usize,    // its last error
            file::nothing as *const () as usize, // write
            file::read as *const () as usize,
            file::skip as *const () as usize,
            file::left as *const () as usize,
            file::yes as *const () as usize, // flush
            file::seek as *const () as usize,
            file::seek_long as *const () as usize,
        ];
        all[..known.len()].copy_from_slice(&known);
        all
    })
}

/// The movie in `file` if it is the credits', read from where the file is.
/// The file is left as it was.
///
/// # Safety
/// `file` is an open file of the title's interface library.
unsafe fn credits_movie(file: *mut File) -> Option<Vec<u8>> {
    // SAFETY: by contract; the same functions, called as the title does.
    unsafe {
        let functions = (*file).functions.cast::<usize>();
        let tell: extern "system" fn(*mut File) -> i32 = std::mem::transmute(*functions.add(4));
        let read: extern "system" fn(*mut File, *mut u8, i32) -> i32 =
            std::mem::transmute(*functions.add(10));
        let seek: extern "system" fn(*mut File, i32, i32) -> i32 =
            std::mem::transmute(*functions.add(14));
        let start = tell(file);
        let mut head = [0u8; 8];
        let ours = read(file, head.as_mut_ptr(), 8) == 8
            && &head[..3] == b"GFX"
            && u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize == LENGTH;
        let mut movie = head.to_vec();
        if ours {
            movie.resize(LENGTH, 0);
            let mut have = 8;
            while have < LENGTH {
                let n = read(file, movie.as_mut_ptr().add(have), (LENGTH - have) as i32);
                if n <= 0 {
                    break;
                }
                have += n as usize;
            }
        }
        seek(file, start, 0);
        (ours && hash(&movie) == HASH).then_some(movie)
    }
}

unsafe extern "system" fn open(stream: usize, file: *mut File, a: usize, b: usize) -> bool {
    // SAFETY: the title's arguments, at its call.
    unsafe {
        let original: unsafe extern "system" fn(usize, *mut File, usize, usize) -> bool =
            std::mem::transmute(BASE.load(Ordering::Relaxed) + OPEN);
        let aspect = f32::from_bits(ASPECT.load(Ordering::Relaxed));
        let wide = if file.is_null() {
            None
        } else {
            credits_movie(file).and_then(|m| widened(&m, aspect))
        };
        let Some(wide) = wide else {
            return original(stream, file, a, b);
        };
        let ours = Box::leak(Box::new(File {
            functions: functions(),
            holders: 1,
            at: 0,
            bytes: Box::leak(wide.into_boxed_slice()),
        }));
        original(stream, ours, a, b)
    }
}

/// Before the title runs, on the hash-verified image, for a screen wider
/// than 16:9.
pub fn install(base: usize, aspect: f32) -> Result<(), larp_loader::DetourError> {
    BASE.store(base, Ordering::Relaxed);
    ASPECT.store(aspect.to_bits(), Ordering::Relaxed);
    let to = (OPEN as i64 - (OPEN_SITE as i64 + 5)) as i32;
    let [a, b, c, d] = to.to_le_bytes();
    // SAFETY: a whole call of the image; the hook has the signature of what
    // it stands in for.
    unsafe {
        larp_loader::call_site(
            base + OPEN_SITE,
            &[0xe8, a, b, c, d],
            open as *const () as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shape as the movie has them: one fill, a rectangle.
    fn shape(id: u16, left: i32, right: i32, kind: u8) -> Vec<u8> {
        let mut out = Out::default();
        out.byte(id as u8);
        out.byte((id >> 8) as u8);
        let bounds = [left, right, 0, HEIGHT];
        let n = bits_for(&bounds);
        out.put(n, 5);
        bounds.iter().for_each(|&v| out.put(v as u32, n));
        out.align();
        out.byte(1);
        out.byte(kind);
        if kind != 0x10 {
            out.byte(4);
            out.byte(0);
        }
        out.put(0, 2);
        let n = bits_for(&[left, 30]);
        out.put(n, 5);
        out.put(left as u32, n);
        out.put(30, n);
        out.align();
        if kind == 0x10 {
            out.byte(2);
            [0, 1, 2, 3, 255, 4, 5, 6].iter().for_each(|&b| out.byte(b));
        }
        out.byte(0);
        out.put(1, 4);
        out.put(0, 4);
        out.put(0b00_0011, 6);
        let n = bits_for(&[right, 0]);
        out.put(n, 5);
        out.put(right as u32, n);
        out.put(0, n);
        out.put(1, 1);
        for (dx, dy) in [
            (0, HEIGHT),
            (left - right, 0),
            (0, -HEIGHT),
            (right - left, 0),
        ] {
            let d = dx + dy;
            let n = bits_for(&[d]);
            out.put(0b11, 2);
            out.put(n - 2, 4);
            out.put(0, 1);
            out.put(u32::from(dy != 0), 1);
            out.put(d as u32, n);
        }
        out.put(0, 6);
        out.bytes
    }

    /// The bounds, the fill's place and the corners of a shape.
    fn read(body: &[u8]) -> ([i32; 4], i32, Vec<[i32; 2]>) {
        let mut b = Bits {
            bytes: body,
            at: 16,
        };
        let n = b.take(5).unwrap();
        let bounds = [0; 4].map(|_: i32| b.signed(n).unwrap());
        b.align();
        assert_eq!(b.byte(), Some(1));
        let kind = b.byte().unwrap();
        if kind != 0x10 {
            b.at += 16;
        }
        assert_eq!(b.take(2), Some(0));
        let n = b.take(5).unwrap();
        let fill = b.signed(n).unwrap();
        assert_eq!(b.signed(n), Some(30));
        b.align();
        if kind == 0x10 {
            assert_eq!(b.byte(), Some(2));
            b.at += 64;
        }
        assert_eq!(b.byte(), Some(0));
        assert_eq!((b.take(4), b.take(4)), (Some(1), Some(0)));
        assert_eq!(b.take(6), Some(3));
        let n = b.take(5).unwrap();
        let mut at = [b.signed(n).unwrap(), b.signed(n).unwrap()];
        assert_eq!(b.take(1), Some(1));
        let mut corners = vec![at];
        while b.take(1) == Some(1) {
            assert_eq!(b.take(1), Some(1));
            let n = b.take(4).unwrap() + 2;
            assert_eq!(b.take(1), Some(1));
            at = [at[0] + b.signed(n).unwrap(), at[1] + b.signed(n).unwrap()];
            corners.push(at);
        }
        assert_eq!(b.take(5), Some(0));
        (bounds, fill, corners)
    }

    fn movie() -> Vec<u8> {
        let mut out = b"GFX*\0\0\0\0".to_vec();
        out.extend_from_slice(&[0, 0, 30, 1, 0]);
        let mut tag = |kind: u16, body: &[u8]| {
            out.extend_from_slice(&(kind << 6 | 63).to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body);
        };
        GRADIENTS
            .iter()
            .for_each(|&id| tag(2, &shape(id, 0, WIDTH - 1, 0x10)));
        PICTURES
            .iter()
            .for_each(|&(id, ..)| tag(2, &shape(id, -2000, 20000, 0x41)));
        tag(39, &[1, 2, 3]);
        out.extend_from_slice(&[0, 0]);
        out
    }

    fn shapes(movie: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let (mut at, mut all) = (13, Vec::new());
        while at + 6 < movie.len() {
            let length = u32::from_le_bytes(movie[at + 2..at + 6].try_into().unwrap()) as usize;
            if movie[at] >> 6 == 2 && movie[at + 1] == 0 {
                let body = &movie[at + 6..at + 6 + length];
                all.push((u16::from_le_bytes([body[0], body[1]]), body.to_vec()));
            }
            at += 6 + length;
        }
        all
    }

    #[test]
    fn the_gradients_take_the_screens_width_and_the_pictures_their_place() {
        let from = movie();
        let to = widened(&from, 32.0 / 9.0).unwrap();
        assert_eq!(
            u32::from_le_bytes(to[4..8].try_into().unwrap()) as usize,
            to.len()
        );
        assert!(to.ends_with(&[1, 2, 3, 0, 0]));
        let all = shapes(&to);
        assert_eq!(all.len(), 11);
        for (id, body) in all {
            let (bounds, fill, corners) = read(&body);
            assert_eq!(corners.first(), corners.last());
            let left = corners.iter().map(|c| c[0]).min().unwrap();
            let right = corners.iter().map(|c| c[0]).max().unwrap();
            assert_eq!([left, right], [bounds[0], bounds[1]]);
            let room = WIDTH; // 32:9 is two 16:9 screens
            if GRADIENTS.contains(&id) {
                assert_eq!((left, right, fill), (0, WIDTH - 1 + room, room / 2));
                assert!(corners.len() > 5); // too long for one edge
            } else {
                let &(_, place, carries_on) = PICTURES.iter().find(|p| p.0 == id).unwrap();
                let by = (room as f32 * place).round() as i32;
                assert_eq!(
                    (left, right, fill),
                    (
                        if carries_on { -2000 } else { -2000 + by },
                        20000 + by,
                        -2000 + by
                    )
                );
            }
        }
    }

    #[test]
    fn a_screen_of_the_movies_shape_and_another_movie_are_left_alone() {
        assert!(widened(&movie(), 16.0 / 9.0).is_none());
        assert!(widened(&movie()[..200], 32.0 / 9.0).is_none());
        let mut other = movie();
        other[13] = 0xff; // a first tag of another kind
        assert!(widened(&other, 32.0 / 9.0).is_none());
    }

    #[test]
    fn a_file_in_memory_reads_as_the_title_expects() {
        let mut f = File {
            functions: functions(),
            holders: 1,
            at: 0,
            bytes: b"GFX*0123456789",
        };
        let p = &raw mut f;
        let mut to = [0u8; 8];
        assert_eq!(
            (file::read(p, to.as_mut_ptr(), 4), &to[..4]),
            (4, &b"GFX*"[..])
        );
        assert_eq!((file::tell(p), file::left(p), file::length(p)), (4, 10, 14));
        assert_eq!(
            (
                file::skip(p, 7),
                file::read(p, to.as_mut_ptr(), 8),
                &to[..3]
            ),
            (7, 3, &b"789"[..])
        );
        assert_eq!(
            (
                file::seek(p, 5, 0),
                file::seek(p, -1, 2),
                file::seek(p, -3, 1)
            ),
            (5, 13, 10)
        );
        assert_eq!(
            (
                std::mem::offset_of!(File, holders),
                functions()[4],
                functions()[10],
                functions()[14]
            ),
            (
                8,
                file::tell as *const () as usize,
                file::read as *const () as usize,
                file::seek as *const () as usize
            )
        );
    }

    /// The title's own movie, where a copy is at hand (`LARP_CREDITS_GFX`).
    #[test]
    fn the_titles_movie_is_the_one_it_is_written_for() {
        let Ok(path) = std::env::var("LARP_CREDITS_GFX") else {
            return;
        };
        let from = std::fs::read(path).unwrap();
        let to = widened(&from, 32.0 / 9.0).unwrap();
        if let Ok(path) = std::env::var("LARP_CREDITS_OUT") {
            std::fs::write(path, &to).unwrap();
        }
        assert_eq!((from.len(), hash(&from)), (LENGTH, HASH));
    }
}
