//! Pictures and pages the title stretches or crops to the whole stage.
//!
//! The interface's layouts name how an element fills its room: at its own
//! shape, stretched to the room, or covering it with the rest cut off. The
//! last two are used for whole pages made for a stage of 16:9, which on a
//! wider stage come out as much wider or lose their top and bottom.
//!
//! What covers (an arcade's last page, the shop previews, the terms' page, a
//! shop's points) gets the size it has at 16:9 and stands in the middle.
//!
//! The art behind menus and alerts is stretched. Its pictures have things at
//! their edges (a pool's ladder on the left, a flamingo on the right) and
//! nothing between, so they are drawn at the shape they have at 16:9 in two
//! parts, cut where they are empty, each at its side of the screen. Art with
//! no such place goes in the middle and is carried on by its mirror image.
//! One picture stays one shape for the title: only the rectangles in it, and
//! how each lays the picture, are other ones.
//!
//! The pages of the mini-games are 3840 units wide, in the middle, and covered
//! by pictures of 2:1, whose sides are cut off by a screen of 16:9. They are cut
//! there, and what is beside them (the pins of the game that waits) is black.
//! So is it while one page gives way to the next: the black rectangle behind
//! them all, which is as wide as they are, is made as wide as the screen.
//!
//! A screen inside the world (a television, a cash machine, the phone) has a
//! stage of its own and is left as it is.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// `(element, size out, size)`: an image's size in its room.
const IMAGE_SIZE: usize = 0x00b4_5c50;
const IMAGE_SIZE_SITES: [usize; 3] = [0x007b_ecaa, 0x00b4_59e5, 0x00b4_5bfd];
/// `(parameters, scale out, room, contents)`: how much a viewbox scales.
const BOX_SCALE: usize = 0x007b_d520;
const BOX_SCALE_SITES: [usize; 3] = [0x007b_d497, 0x012a_5051, 0x01fb_d4e7];
/// How the element's parameters say it fills its room.
const STRETCH: usize = 0x00b4_5d00;
const COVER: u32 = 3;
/// An image's own size; its place in the class and the function that is there.
const OWN_SIZE_SLOT: usize = 38;
const OWN_SIZE: usize = 0x015b_e700;
/// Whether the picture comes from the texture store, or from a dictionary.
const FROM_STORE: usize = 0x013b_8930;
const FROM_DICTIONARY: usize = 0x015b_e8b0;

const PARAMETERS: usize = 0xe8;
const OWNER: usize = 0x88;
const STORE_NAME: usize = 0x198;

/// The stage's height in the layouts' units, and the width that goes with it.
const HEIGHT: f32 = 2160.0;
const WIDTH: f32 = 3840.0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ASPECT: AtomicU32 = AtomicU32::new(0);

fn is_stage([width, height]: [f32; 2], aspect: f32) -> bool {
    (height - HEIGHT).abs() < 8.0 && (width - HEIGHT * aspect).abs() < 8.0
}

/// The size of a page's picture in a room as wide as the stage.
fn page_size(room: [f32; 2], aspect: f32) -> Option<[f32; 2]> {
    is_stage(room, aspect).then_some([WIDTH, room[1]])
}

/// The scale of contents made for 16:9 that reach past the stage.
fn page_scale(
    scale: [f32; 2],
    room: [f32; 2],
    contents: [f32; 2],
    aspect: f32,
) -> Option<[f32; 2]> {
    let [width, height] = contents;
    if !is_stage(room, aspect) || !(width > 0.0 && height > 0.0) || width / height > 1.9 {
        return None;
    }
    let whole = (room[0] / width).min(room[1] / height);
    (scale[0] > whole * 1.001).then_some([whole; 2])
}

unsafe extern "system" fn image_size(
    element: usize,
    out: *mut [f32; 2],
    room: *const [f32; 2],
) -> usize {
    // SAFETY: the title's arguments, at its calls; the functions are its own
    // and read the element they are given.
    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        let original: unsafe extern "system" fn(usize, *mut [f32; 2], *const [f32; 2]) -> usize =
            std::mem::transmute(base + IMAGE_SIZE);
        let given = room.read_unaligned();
        let answer = original(element, out, room);
        let Some(size) = page_size(given, f32::from_bits(ASPECT.load(Ordering::Relaxed))) else {
            return answer;
        };
        let word = |at: usize| (at as *const usize).read_unaligned();
        if word(word(element) + OWN_SIZE_SLOT * 8) != base + OWN_SIZE {
            return answer;
        }
        let stretch: unsafe extern "system" fn(usize) -> u32 = std::mem::transmute(base + STRETCH);
        if stretch(word(element + PARAMETERS)) != COVER {
            return answer;
        }
        let store: unsafe extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(base + FROM_STORE);
        let dictionary: unsafe extern "system" fn(usize) -> u8 =
            std::mem::transmute(base + FROM_DICTIONARY);
        if store(word(element + OWNER), word(element + STORE_NAME)) != 0 || dictionary(element) != 0
        {
            out.write_unaligned(size);
        }
        answer
    }
}

unsafe extern "system" fn box_scale(
    parameters: usize,
    out: *mut [f32; 2],
    room: *const [f32; 2],
    contents: *const [f32; 2],
) -> usize {
    // SAFETY: as above.
    unsafe {
        let original: unsafe extern "system" fn(
            usize,
            *mut [f32; 2],
            *const [f32; 2],
            *const [f32; 2],
        ) -> usize = std::mem::transmute(BASE.load(Ordering::Relaxed) + BOX_SCALE);
        let (given, holds) = (room.read_unaligned(), contents.read_unaligned());
        let answer = original(parameters, out, room, contents);
        let aspect = f32::from_bits(ASPECT.load(Ordering::Relaxed));
        if let Some(scale) = page_scale(out.read_unaligned(), given, holds, aspect) {
            out.write_unaligned(scale);
        }
        answer
    }
}

/// `(where, store, size, part, parent, still) -> shape`: a rectangle of a
/// picture of the texture store.
const STORE_SHAPE: usize = 0x0231_10d0;
const STORE_SHAPE_SITES: [usize; 2] = [0x00eb_87b4, 0x00eb_c24d];
/// `(place, size) -> shape`: a rectangle of another size, of the picture that
/// is in the place. The title makes one each time it lays a page out anew.
const OTHER_SIZE: usize = 0x00eb_ade0;
const OTHER_SIZE_SITES: [usize; 2] = [0x00eb_3c0f, 0x0571_e3d5];

/// The classes of what a shape is filled with: a picture, a part of one, and
/// what a picture draws from. Where each has the next, and the last its
/// texture (through one more list).
const PICTURE: usize = 0x0663_39a0;
const PICTURE_PART: usize = 0x0663_8780;
const SOURCE: usize = 0x0658_da80;
const PART_WHOLE: usize = 0x28;
const PICTURE_SOURCE: usize = 0x10;
const SOURCE_TEXTURES: usize = 0x60;
/// `(name) -> entry`: the texture store's entry of a picture; in it, which of
/// the loaded textures it is; those, 16 bytes each, the texture first.
const STORE_ENTRY: usize = 0x04f6_6960;
const ENTRY_LOADED: usize = 0x06;
const LOADED: usize = 0x09c3_e108;

/// In a shape: its fills and its path, each a list (where, how many, room).
const FILLS: usize = 0x18;
const PATH: usize = 0x68;
/// `(list, list, how many)` and `(list, how many)`.
const SET_FILLS: usize = 0x0025_ea80;
const SET_PATH: usize = 0x01d6_5280;
/// The memory everything of the interface is in. Its class gives the part
/// that something is in (`(memory, thing)`), that one's a new thing (`(part,
/// size, 0)`).
const MEMORY: usize = 0x0abc_c310;
const PART_OF: usize = 0x78;
const NEW: usize = 0x50;
/// In a picture's class: one more user of it.
const ONE_MORE: usize = 0x08;

/// How a shape is filled with a picture.
#[repr(C)]
#[derive(Clone, Copy)]
struct Fill {
    class: usize,
    users: u32,
    _a: u32,
    picture: usize,
    gradient: usize,
    /// From the shape's twentieths to the picture's pixels, two rows of four.
    matrix: [f32; 8],
    rest: [u32; 4],
}
const _: () = assert!(std::mem::size_of::<Fill>() == 0x50);

/// A shape's list of fills holds these.
#[repr(C)]
#[derive(Clone, Copy)]
struct Style {
    colour: u32,
    _a: u32,
    fill: *mut Fill,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Art {
    /// Cut at this share of its width: what is left of it stands at the left
    /// side of the screen, the rest at the right side.
    Cut(f32),
    /// In the middle, its mirror image on both sides.
    Mirrored,
    /// Of a mini-game's page: the 16:9 middle of it, and black on both sides.
    Page,
}

/// The menus' and alerts' art, by its name in the texture store. Where each is
/// cut is the middle of its widest run of empty columns.
const ART: [(u64, Art); 25] = [
    (0xd4f2_e0fd_0b83_f7dd, Art::Cut(0.542)), // a pool's ladder, a toy flamingo
    (0x79a4_50a2_ab85_66a4, Art::Cut(0.0)),   // flamingos
    (0x519e_ab54_449a_40f8, Art::Cut(0.0)),   // palms
    (0xaa0a_b9db_55f6_8ac8, Art::Cut(0.0)),   // palms
    (0x81d6_3cac_5cb4_3c34, Art::Cut(1.0)),   // a pool's ladder
    (0x67a5_0617_be78_a3e1, Art::Cut(1.0)),   // a car
    (0x14f4_5a4b_f987_1ebf, Art::Mirrored),   // a beach from above
    (0x0f5d_bed6_896c_69c7, Art::Mirrored),   // a fence
    (0x5632_6549_f92c_574a, Art::Mirrored),   // a city's shore
    // Street Trash III: menu, controls, best players, the end's rim, title
    (0xe2ce_73ba_e4e4_259a, Art::Page),
    (0x317e_ae33_a492_f6a3, Art::Page),
    (0x2b5b_4919_e72c_3fc8, Art::Page),
    (0xaa99_2e83_dae9_a7c0, Art::Page),
    (0xa669_f467_df1e_1dd1, Art::Page),
    // Time Jackers: menu, controls, best players, a page without marks
    (0xb354_32be_e0bb_45e2, Art::Page),
    (0x651e_6b10_6aca_e861, Art::Page),
    (0x5385_6a00_0f50_87f6, Art::Page),
    (0xdeef_fe71_b7bf_9601, Art::Page),
    // Tenebrae Lux: title, menu, controls
    (0x0919_e821_6649_8c20, Art::Page),
    (0x93e1_8eb4_df64_9eb0, Art::Page),
    (0x4423_fc35_fc42_d140, Art::Page),
    // Bang! For Your Buck: title, menu, a page without marks, and the board of
    // its controls and best players
    (0x4aa7_d313_5228_36d8, Art::Page),
    (0x9dae_96de_7843_5515, Art::Page),
    (0x180b_211e_fed3_e332, Art::Page),
    (0x83ae_bd19_050e_2379, Art::Page),
];

/// From where to where of the stage, which way the picture lies (1 or -1), and
/// where on the stage its left edge is (its right edge, if mirrored it is).
type Part = (f32, f32, f32, f32);

fn parts(art: Art, width: f32) -> Vec<Part> {
    match art {
        Art::Page => vec![((width - WIDTH) / 2.0, (width + WIDTH) / 2.0, 1.0, 0.0)],
        Art::Cut(at) => {
            let left = (0.0, at * WIDTH, 1.0, 0.0);
            let right = (width - (1.0 - at) * WIDTH, width, 1.0, width - WIDTH);
            [left, right]
                .into_iter()
                .filter(|p| p.1 - p.0 > 1.0)
                .collect()
        }
        Art::Mirrored => {
            let side = (width - WIDTH) / 2.0;
            vec![
                (side, side + WIDTH, 1.0, side),
                (0.0, side, -1.0, side),
                (side + WIDTH, width, -1.0, width - side + WIDTH),
            ]
        }
    }
}

/// The picture's place in a part, from its place in the whole stage.
fn part_matrix(whole: [f32; 8], part: Part, width: f32) -> [f32; 8] {
    let (_, _, way, edge) = part;
    let mut matrix = whole;
    matrix[0] = whole[0] * width / WIDTH * way;
    matrix[3] = -matrix[0] * edge * 20.0;
    matrix
}

/// What is beside the page, from where to where of its picture, which is
/// `width` wide and in the middle of a stage of `stage`.
fn beside_page(width: f32, stage: f32) -> [(f32, f32); 2] {
    let out = (stage - width) / 2.0;
    [
        (-out, (width - WIDTH) / 2.0),
        ((width + WIDTH) / 2.0, width + out),
    ]
}

/// Whether a picture of this size covers a page that is in the middle.
fn covers_page([width, height]: [f32; 2]) -> bool {
    (height - HEIGHT).abs() < 8.0 && (width - 2.0 * HEIGHT).abs() < 8.0
}

/// Whether art of this kind has its place in a rectangle of this size.
fn has_place(art: Art, size: [f32; 2], aspect: f32) -> bool {
    if art == Art::Page {
        covers_page(size) && HEIGHT * aspect >= size[0]
    } else {
        is_stage(size, aspect)
    }
}

/// Where the title makes the shape of a rectangle of one colour: it asks for
/// the size of the element, then for `(shape, where, size, ..)`.
const COLOUR_SIZE_SITE: usize = 0x016d_623e;
const COLOUR_SIZE: usize = 0x0059_3e30;
const COLOUR_SHAPE_SITE: usize = 0x016d_62d7;
const COLOUR_SHAPE: usize = 0x01a3_2c90;
/// In an element, what it is in; the classes the rectangle behind the
/// mini-games' pages is in, from the inside out: a panel, a viewbox, a safe
/// zone. No other of a page's size has the same.
const PARENT: usize = 0x70;
const BEHIND_PAGES: [usize; 3] = [0x0631_0470, 0x0631_2440, 0x061a_16d0];

thread_local! {
    /// Whether the rectangle that this thread makes is that one.
    static BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// From where and how wide the rectangle behind the pages is on a stage.
fn behind_pages(aspect: f32) -> (f32, f32) {
    let stage = HEIGHT * aspect;
    ((WIDTH - stage) / 2.0, stage)
}

/// Whether the element is that rectangle.
///
/// # Safety
/// It is an element of the title's; what one is in is an element or nothing.
unsafe fn is_behind_pages(element: usize, size: [f32; 2], base: usize) -> bool {
    // SAFETY: as this function's contract.
    let word = |at: usize| unsafe { (at as *const usize).read_unaligned() };
    let mut at = element;
    is_stage(size, WIDTH / HEIGHT)
        && BEHIND_PAGES.iter().all(|class| {
            at = word(at + PARENT);
            at != 0 && word(at) == base + class
        })
}

unsafe extern "system" fn colour_size(element: usize) -> *const [f32; 2] {
    // SAFETY: the title's element, at its call.
    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        let original: unsafe extern "system" fn(usize) -> *const [f32; 2] =
            std::mem::transmute(base + COLOUR_SIZE);
        let size = original(element);
        BEHIND.set(is_behind_pages(element, size.read_unaligned(), base));
        size
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn colour_shape(
    shape: usize,
    from: *mut [f32; 2],
    size: *mut [f32; 2],
    fill: usize,
    line: usize,
    a: f32,
    b: f32,
    c: f32,
    d: f32,
) -> usize {
    // SAFETY: the title's arguments, at its call: the place and the size are
    // on its stack, for this call only.
    unsafe {
        if BEHIND.take() {
            let (left, width) = behind_pages(f32::from_bits(ASPECT.load(Ordering::Relaxed)));
            (*from)[0] = left;
            (*size)[0] = width;
        }
        let original: unsafe extern "system" fn(
            usize,
            *mut [f32; 2],
            *mut [f32; 2],
            usize,
            usize,
            f32,
            f32,
            f32,
            f32,
        ) -> usize = std::mem::transmute(BASE.load(Ordering::Relaxed) + COLOUR_SHAPE);
        original(shape, from, size, fill, line, a, b, c, d)
    }
}

/// The path of the title's rectangle: begin; fills 1, 0 and no line; to its
/// first corner; lines to the other three and back; its end; the path's end.
const RECTANGLE: usize = 52;
const LINES: [usize; 5] = [5, 14, 23, 32, 41];

fn is_rectangle(path: &[u8]) -> bool {
    path.len() == RECTANGLE
        && path[..5] == [0, 1, 4, 0, 0]
        && path[LINES[0]] == 2
        && LINES[1..].iter().all(|&at| path[at] == 3)
        && path[50..] == [6, 7]
}

/// The path of rectangles from where to where, each with its fill (from 1).
fn parts_path(rectangle: &[u8], parts: &[(f32, f32, u8)]) -> Vec<u8> {
    let mut path = vec![0];
    for &(from, to, fill) in parts {
        path.extend([1, fill << 2, 0, 0]);
        for (corner, at) in LINES.into_iter().enumerate() {
            let x = if matches!(corner, 1 | 2) { to } else { from };
            path.push(rectangle[at]);
            path.extend((x * 20.0).to_le_bytes());
            path.extend(&rectangle[at + 5..at + 9]);
        }
        path.push(6);
    }
    path.push(7);
    path
}

/// The parts in place of the one rectangle a new shape of the title is.
unsafe fn in_parts(shape: usize, art: Art, width: f32) -> bool {
    // SAFETY: a shape the title made and has shown to nobody yet, of the
    // hash-verified image; its lists are changed by the title's own functions.
    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        let word = |at: usize| (at as *const usize).read_unaligned();
        let path =
            std::slice::from_raw_parts(word(shape + PATH) as *const u8, word(shape + PATH + 8))
                .to_vec();
        if !is_rectangle(&path) || word(shape + FILLS + 8) != 1 {
            return false;
        }
        let first = (word(shape + FILLS) as *const Style).read_unaligned();
        if first.fill.is_null() {
            return false;
        }
        let whole = first.fill.read_unaligned();
        if whole.picture == 0 || whole.gradient != 0 {
            return false;
        }
        let parts = parts(art, width);
        let mut styles = vec![first];
        if art != Art::Page {
            let memory = word(base + MEMORY);
            let part_of: unsafe extern "system" fn(usize, usize) -> usize =
                std::mem::transmute(word(word(memory) + PART_OF));
            let heap = part_of(memory, first.fill as usize);
            let new: unsafe extern "system" fn(usize, usize, usize) -> *mut Fill =
                std::mem::transmute(word(word(heap) + NEW));
            for _ in 1..parts.len() {
                let fill = new(heap, std::mem::size_of::<Fill>(), 0);
                if fill.is_null() {
                    return false;
                }
                let one_more: unsafe extern "system" fn(usize) =
                    std::mem::transmute(word(word(whole.picture) + ONE_MORE));
                one_more(whole.picture);
                fill.write_unaligned(Fill { users: 1, ..whole });
                styles.push(Style { fill, ..first });
            }
            for (style, part) in styles.iter().zip(&parts) {
                (&raw mut (*style.fill).matrix).write_unaligned(part_matrix(
                    whole.matrix,
                    *part,
                    width,
                ));
            }
        }
        let mut drawn: Vec<_> = parts
            .iter()
            .zip(1..)
            .map(|(p, fill)| (p.0, p.1, fill))
            .collect();
        if art == Art::Page {
            // One without a picture is its colour alone.
            styles.push(Style {
                colour: 0xff00_0000,
                fill: std::ptr::null_mut(),
                ..first
            });
            let stage = HEIGHT * f32::from_bits(ASPECT.load(Ordering::Relaxed));
            drawn.extend(beside_page(width, stage).map(|(from, to)| (from, to, 2)));
        }
        let set_fills: unsafe extern "system" fn(usize, usize, usize) =
            std::mem::transmute(base + SET_FILLS);
        set_fills(shape + FILLS, shape + FILLS, styles.len());
        for (i, style) in styles.iter().enumerate() {
            (word(shape + FILLS) as *mut Style)
                .add(i)
                .write_unaligned(*style);
        }
        let path = parts_path(&path, &drawn);
        let set_path: unsafe extern "system" fn(usize, usize) =
            std::mem::transmute(base + SET_PATH);
        set_path(shape + PATH, path.len());
        (word(shape + PATH) as *mut u8).copy_from_nonoverlapping(path.as_ptr(), path.len());
        true
    }
}

/// The menu or alert art a shape of the title is filled with, by the texture.
unsafe fn art_in(shape: usize) -> Option<u64> {
    // SAFETY: a shape the title just made, of the hash-verified image; every
    // step is one the title takes, into an object whose class is looked at.
    unsafe {
        let base = BASE.load(Ordering::Relaxed);
        let word = |at: usize| (at as *const usize).read_unaligned();
        if word(shape + FILLS + 8) != 1 {
            return None;
        }
        let fill = (word(shape + FILLS) as *const Style).read_unaligned().fill;
        if fill.is_null() {
            return None;
        }
        let mut picture = fill.read_unaligned().picture;
        if picture != 0 && word(picture) == base + PICTURE_PART {
            picture = word(picture + PART_WHOLE);
        }
        if picture == 0 || word(picture) != base + PICTURE {
            return None;
        }
        let source = word(picture + PICTURE_SOURCE);
        if source == 0 || word(source) != base + SOURCE || word(source + SOURCE_TEXTURES) == 0 {
            return None;
        }
        let texture = word(word(source + SOURCE_TEXTURES));
        let entry_of: unsafe extern "system" fn(u64) -> usize =
            std::mem::transmute(base + STORE_ENTRY);
        let loaded = word(base + LOADED);
        ART.iter().map(|a| a.0).find(|&name| {
            let entry = entry_of(name);
            texture != 0
                && loaded != 0
                && entry != 0
                && word(
                    loaded
                        + usize::from(((entry + ENTRY_LOADED) as *const u16).read_unaligned()) * 16,
                ) == texture
        })
    }
}

/// A new rectangle of the picture `name`.
unsafe fn made(shape: usize, name: u64, size: [f32; 2]) -> usize {
    if shape != 0
        && let Some(&(_, art)) = ART.iter().find(|a| a.0 == name)
        && has_place(art, size, f32::from_bits(ASPECT.load(Ordering::Relaxed)))
    {
        // SAFETY: the shape is the title's, just made.
        unsafe { in_parts(shape, art, size[0]) };
    }
    shape
}

unsafe extern "system" fn store_shape(
    place: usize,
    store: u64,
    size: *const [f32; 2],
    part: usize,
    parent: usize,
    still: usize,
) -> usize {
    // SAFETY: the title's arguments, at its calls.
    unsafe {
        let original: unsafe extern "system" fn(
            usize,
            u64,
            *const [f32; 2],
            usize,
            usize,
            usize,
        ) -> usize = std::mem::transmute(BASE.load(Ordering::Relaxed) + STORE_SHAPE);
        let given = size.read_unaligned();
        made(
            original(place, store, size, part, parent, still),
            store,
            given,
        )
    }
}

unsafe extern "system" fn other_size(place: usize, size: *const [f32; 2]) -> usize {
    // SAFETY: as above.
    unsafe {
        let original: unsafe extern "system" fn(usize, *const [f32; 2]) -> usize =
            std::mem::transmute(BASE.load(Ordering::Relaxed) + OTHER_SIZE);
        let given = size.read_unaligned();
        let shape = original(place, size);
        if shape == 0
            || !(covers_page(given)
                || is_stage(given, f32::from_bits(ASPECT.load(Ordering::Relaxed))))
        {
            return shape;
        }
        match art_in(shape) {
            Some(name) => made(shape, name, given),
            None => shape,
        }
    }
}

/// `call target` at `site`.
fn call_code(site: usize, target: usize) -> [u8; 5] {
    let [a, b, c, d] = ((target as i64 - (site as i64 + 5)) as i32).to_le_bytes();
    [0xe8, a, b, c, d]
}

/// Before the title runs, on an output of `aspect`, wider than 16:9, with the
/// wide virtual stage installed.
pub fn install(base: usize, aspect: f32) -> Result<(), larp_loader::DetourError> {
    BASE.store(base, Ordering::Relaxed);
    ASPECT.store(aspect.to_bits(), Ordering::Relaxed);
    // SAFETY: whole instructions of the hash-verified image; the hooks have
    // the signatures of the functions they stand in for.
    unsafe {
        for site in IMAGE_SIZE_SITES {
            larp_loader::call_site(
                base + site,
                &call_code(site, IMAGE_SIZE),
                image_size as *const () as usize,
            )?;
        }
        for site in BOX_SCALE_SITES {
            larp_loader::call_site(
                base + site,
                &call_code(site, BOX_SCALE),
                box_scale as *const () as usize,
            )?;
        }
        for site in STORE_SHAPE_SITES {
            larp_loader::call_site(
                base + site,
                &call_code(site, STORE_SHAPE),
                store_shape as *const () as usize,
            )?;
        }
        for site in OTHER_SIZE_SITES {
            larp_loader::call_site(
                base + site,
                &call_code(site, OTHER_SIZE),
                other_size as *const () as usize,
            )?;
        }
        let code = call_code(COLOUR_SIZE_SITE, COLOUR_SIZE);
        larp_loader::call_site(
            base + COLOUR_SIZE_SITE,
            &code,
            colour_size as *const () as usize,
        )?;
        let code = call_code(COLOUR_SHAPE_SITE, COLOUR_SHAPE);
        larp_loader::call_site(
            base + COLOUR_SHAPE_SITE,
            &code,
            colour_shape as *const () as usize,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f32 = 32.0 / 9.0;

    #[test]
    fn the_calls_are_the_ones_in_the_title() {
        let codes = |sites: [usize; 3], target| sites.map(|site| call_code(site, target));
        assert_eq!(
            codes(IMAGE_SIZE_SITES, IMAGE_SIZE),
            [
                [0xe8, 0xa1, 0x6f, 0x38, 0x00],
                [0xe8, 0x66, 0x02, 0x00, 0x00],
                [0xe8, 0x4e, 0x00, 0x00, 0x00]
            ]
        );
        assert_eq!(
            codes(BOX_SCALE_SITES, BOX_SCALE),
            [
                [0xe8, 0x84, 0x00, 0x00, 0x00],
                [0xe8, 0xca, 0x84, 0x51, 0xff],
                [0xe8, 0x34, 0x00, 0x80, 0xfe]
            ]
        );
        assert_eq!(
            STORE_SHAPE_SITES.map(|site| call_code(site, STORE_SHAPE)),
            [
                [0xe8, 0x17, 0x89, 0x45, 0x01],
                [0xe8, 0x7e, 0x4e, 0x45, 0x01]
            ]
        );
        assert_eq!(
            OTHER_SIZE_SITES.map(|site| call_code(site, OTHER_SIZE)),
            [
                [0xe8, 0xcc, 0x71, 0x00, 0x00],
                [0xe8, 0x06, 0xca, 0x79, 0xfb]
            ]
        );
        assert_eq!(
            call_code(COLOUR_SIZE_SITE, COLOUR_SIZE),
            [0xe8, 0xed, 0xdb, 0xeb, 0xfe]
        );
        assert_eq!(
            call_code(COLOUR_SHAPE_SITE, COLOUR_SHAPE),
            [0xe8, 0xb4, 0xc9, 0x35, 0x00]
        );
    }

    #[test]
    fn a_page_keeps_its_16_by_9_size_in_the_whole_stage_alone() {
        assert_eq!(page_size([7680.0, 2160.0], WIDE), Some([3840.0, 2160.0]));
        let ultrawide = 3440.0 / 1440.0;
        assert_eq!(
            page_size([2160.0 * ultrawide, 2160.0], ultrawide),
            Some([3840.0, 2160.0])
        );
        // The 16:9 middle, a panel, a phone's stage, room without a limit.
        for room in [
            [3840.0, 2160.0],
            [1280.0, 2160.0],
            [864.0, 1536.0],
            [f32::INFINITY, f32::INFINITY],
            [f32::NAN, 2160.0],
        ] {
            assert_eq!(page_size(room, WIDE), None);
        }
    }

    #[test]
    fn a_viewbox_scales_its_page_as_at_16_by_9() {
        let stage = [7680.0, 2160.0];
        // The terms' page, covering; a laptop's, stretched.
        assert_eq!(
            page_scale([2.0, 2.0], stage, [3840.0, 2160.0], WIDE),
            Some([1.0, 1.0])
        );
        assert_eq!(
            page_scale([2.0, 1.0], stage, [3840.0, 2160.0], WIDE),
            Some([1.0, 1.0])
        );
        // A shop's points: the scale they have on a stage of 3840 by 2160.
        let points = [3836.0, 2050.0];
        let at_16_by_9 = (3840.0f32 / points[0]).max(2160.0 / points[1]);
        assert_eq!(
            page_scale([7680.0 / 3836.0; 2], stage, points, WIDE),
            Some([at_16_by_9; 2])
        );
        // At its own shape already; made for the wide stage; not the stage.
        assert_eq!(page_scale([1.0, 1.0], stage, [3840.0, 2160.0], WIDE), None);
        assert_eq!(page_scale([1.0, 1.0], stage, [7680.0, 2160.0], WIDE), None);
        assert_eq!(
            page_scale([2.0, 2.0], [1920.0, 1080.0], [960.0, 540.0], WIDE),
            None
        );
    }

    /// The title's rectangle over a stage of 7680 by 2160.
    fn rectangle() -> Vec<u8> {
        let mut path = vec![0, 1, 4, 0, 0];
        for (i, [x, y]) in [
            [0.0, 0.0],
            [7680.0, 0.0],
            [7680.0, 2160.0],
            [0.0, 2160.0],
            [0.0, 0.0f32],
        ]
        .into_iter()
        .enumerate()
        {
            path.push(if i == 0 { 2 } else { 3 });
            path.extend((x * 20.0f32).to_le_bytes());
            path.extend((y * 20.0f32).to_le_bytes());
        }
        path.extend([6, 7]);
        path
    }

    #[test]
    fn art_is_drawn_at_its_16_by_9_shape_from_side_to_side() {
        // 2048 pixels over 7680 units of 20.
        let whole = [
            2048.0 / 7680.0 / 20.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1024.0 / 2160.0 / 20.0,
            0.0,
            0.0,
        ];
        let shown = |m: [f32; 8], x: f32| (m[0] * x * 20.0 + m[3]) / 2048.0;
        for art in ART.map(|a| a.1).into_iter().filter(|&art| art != Art::Page) {
            let all = parts(art, 7680.0);
            for part in &all {
                let m = part_matrix(whole, *part, 7680.0);
                assert_eq!(m[4..], whole[4..]);
                let (a, b) = (shown(m, part.0), shown(m, part.1));
                assert!(
                    a > -1e-4 && a < 1.0001 && b > -1e-4 && b < 1.0001,
                    "{art:?} {part:?} {a} {b}"
                );
                assert!(((b - a).abs() - (part.1 - part.0) / 3840.0).abs() < 1e-4);
            }
            match art {
                Art::Page => unreachable!(),
                Art::Cut(_) => {
                    // All of the picture, once.
                    let sum: f32 = all.iter().map(|p| p.1 - p.0).sum();
                    assert!((sum - 3840.0).abs() < 0.01);
                }
                Art::Mirrored => {
                    // The whole stage, without a seam.
                    let at = |i: usize, x: f32| shown(part_matrix(whole, all[i], 7680.0), x);
                    assert!(
                        (at(0, 1920.0) - at(1, 1920.0)).abs() < 1e-4
                            && (at(0, 5760.0) - at(2, 5760.0)).abs() < 1e-4
                    );
                    assert_eq!(
                        (all[1].0, all[1].1, all[0].1, all[2].0, all[2].1),
                        (0.0, all[0].0, all[2].0, 5760.0, 7680.0)
                    );
                }
            }
        }
        let ladder = parts(Art::Cut(0.542), 5160.0);
        assert!(
            (ladder[0].1 - 2081.28).abs() < 0.01
                && (ladder[1].0 - 3401.28).abs() < 0.01
                && ladder[1].3 == 1320.0
        );
    }

    #[test]
    fn the_paths_parts_are_rectangles_as_the_titles() {
        let title = rectangle();
        assert!(is_rectangle(&title));
        // The one part that is the whole stage is what the title wrote.
        assert_eq!(parts_path(&title, &[(0.0, 7680.0, 1)]), title);
        let [a, b] = parts(Art::Cut(0.542), 7680.0)[..] else {
            panic!()
        };
        let two = parts_path(&title, &[(a.0, a.1, 1), (b.0, b.1, 2)]);
        assert_eq!(two.len(), 1 + 2 * 50 + 1);
        assert_eq!(
            (
                two[1], two[2], two[50], two[51], two[52], two[100], two[101]
            ),
            (1, 4, 6, 1, 8, 6, 7)
        );
        assert!(!is_rectangle(&two));
        assert!(!is_rectangle(&title[..51]));
    }

    #[test]
    fn a_mini_games_page_is_cut_as_at_16_by_9_with_black_beside_it() {
        assert_eq!(parts(Art::Page, 4320.0)[0].0, 240.0);
        for aspect in [64.0 / 27.0, 43.0 / 18.0, WIDE, 48.0 / 9.0] {
            assert!(
                has_place(Art::Page, [4320.0, 2160.0], aspect)
                    && !has_place(Art::Page, [3840.0, 2160.0], aspect)
            );
            let stage = 2160.0 * aspect;
            let page = parts(Art::Page, 4320.0)[0];
            let [left, right] = beside_page(4320.0, stage);
            // All of the stage, without a gap; its middle is the picture's.
            assert_eq!((left.1, right.0), (page.0, page.1));
            assert!(
                (right.1 - left.0 - stage).abs() < 0.01 && (left.0 + right.1 - 4320.0).abs() < 0.01
            );
        }
        assert!(
            !has_place(Art::Mirrored, [4320.0, 2160.0], WIDE)
                && has_place(Art::Mirrored, [7680.0, 2160.0], WIDE)
        );
        let names: std::collections::HashSet<_> = ART.iter().map(|a| a.0).collect();
        assert_eq!(names.len(), ART.len());
    }

    #[test]
    fn only_the_rectangle_behind_the_mini_games_pages_is_made_as_wide_as_the_screen() {
        let element = |class: usize, parent: usize| {
            let mut e = vec![class; 16];
            e[PARENT / 8] = parent;
            e
        };
        let is_it = |classes: [usize; 3], size: [f32; 2]| {
            let zone = element(classes[2], 0);
            let scaled = element(classes[1], zone.as_ptr() as usize);
            let panel = element(classes[0], scaled.as_ptr() as usize);
            let rectangle = element(1, panel.as_ptr() as usize);
            // SAFETY: laid out as the title's.
            unsafe { is_behind_pages(rectangle.as_ptr() as usize, size, 0) }
        };
        let [panel, scaled, zone] = BEHIND_PAGES;
        assert!(is_it(BEHIND_PAGES, [3840.0, 2160.0]));
        assert!(!is_it(BEHIND_PAGES, [3840.0, 400.0]) && !is_it(BEHIND_PAGES, [7680.0, 2160.0]));
        assert!(
            !is_it([panel, scaled, panel], [3840.0, 2160.0])
                && !is_it([zone, scaled, zone], [3840.0, 2160.0])
        );
        // A page has 1920 units of the stage of 7680 on each side.
        assert_eq!(behind_pages(WIDE), (-1920.0, 7680.0));
        assert_eq!(behind_pages(16.0 / 9.0), (0.0, 3840.0));
    }
}
