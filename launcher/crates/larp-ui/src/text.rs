use std::{
    cell::OnceCell,
    collections::HashMap,
    path::{Path, PathBuf},
};

use fontdue::{Font, FontSettings};

pub const ATLAS_SIZE: u32 = 2048;
const PAD: u32 = 1;

pub static INTER_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
pub static INTER_SEMIBOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf");

/// System fonts used for characters Inter does not cover (CJK and other
/// non-Latin scripts). Loaded lazily on the first missing glyph.
struct FallbackFonts {
    regular: Font,
    semibold: Font,
}

impl FallbackFonts {
    fn pick(&self, weight: Weight) -> &Font {
        match weight {
            Weight::Regular => &self.regular,
            Weight::Semibold => &self.semibold,
        }
    }
}

fn load_font_file(path: &Path, collection_index: u32) -> Option<Font> {
    let bytes = std::fs::read(path).ok()?;
    Font::from_bytes(
        bytes,
        FontSettings {
            scale: 64.0,
            collection_index,
            ..FontSettings::default()
        },
    )
    .ok()
}

fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("WINDIR").or_else(|_| std::env::var("SystemRoot")) {
        dirs.push(PathBuf::from(dir).join("Fonts"));
    }
    #[cfg(not(windows))]
    dirs.extend([
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
        PathBuf::from("/System/Library/Fonts"),
    ]);
    dirs
}

fn first_font(candidates: &[(&str, u32)], dirs: &[PathBuf]) -> Option<Font> {
    for (name, index) in candidates {
        for dir in dirs {
            if let Some(font) = load_font_file(&dir.join(name), *index) {
                return Some(font);
            }
        }
    }
    None
}

fn load_fallback_fonts() -> Option<FallbackFonts> {
    if let Some(path) = std::env::var_os("LARP_UI_FONT_REGULAR").map(PathBuf::from) {
        let regular = load_font_file(&path, 0)?;
        let semibold = std::env::var_os("LARP_UI_FONT_SEMIBOLD")
            .map(PathBuf::from)
            .and_then(|p| load_font_file(&p, 0))
            .unwrap_or_else(|| regular.clone());
        return Some(FallbackFonts { regular, semibold });
    }
    let dirs = font_dirs();
    let regular = first_font(
        &[
            ("msyh.ttc", 0),
            ("msyh.ttf", 0),
            ("Deng.ttf", 0),
            ("simhei.ttf", 0),
            ("simsun.ttc", 0),
            ("NotoSansCJK-Regular.ttc", 0),
            ("NotoSansSC-Regular.otf", 0),
            ("NotoSansSC-Regular.ttf", 0),
        ],
        &dirs,
    )?;
    let semibold = first_font(
        &[
            ("msyhbd.ttc", 0),
            ("msyhbd.ttf", 0),
            ("Dengb.ttf", 0),
            ("simhei.ttf", 0),
        ],
        &dirs,
    )
    .unwrap_or_else(|| regular.clone());
    Some(FallbackFonts { regular, semibold })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Semibold,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtlasGlyph {
    pub uv: [u16; 4],
    pub xmin: i32,
    pub ymin: i32,
    pub advance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedGlyph {
    pub x: i32,
    pub y: i32,
    pub uv: [u16; 4],
}

#[derive(Debug)]
pub struct GlyphAtlas {
    pixels: Vec<u8>,
    cursor_x: u32,
    cursor_y: u32,
    row_h: u32,
    revision: u64,
    generation: u64,
    replacement: [u16; 4],
}

#[derive(Debug, PartialEq, Eq)]
pub struct AtlasFull;

pub const REPLACEMENT_W: u32 = 8;
pub const REPLACEMENT_H: u32 = 12;

fn replacement_box() -> [u8; (REPLACEMENT_W * REPLACEMENT_H) as usize] {
    let mut c = [0u8; (REPLACEMENT_W * REPLACEMENT_H) as usize];
    for y in 0..REPLACEMENT_H {
        for x in 0..REPLACEMENT_W {
            if x == 0 || y == 0 || x == REPLACEMENT_W - 1 || y == REPLACEMENT_H - 1 {
                c[(y * REPLACEMENT_W + x) as usize] = 255;
            }
        }
    }
    c
}

impl GlyphAtlas {
    fn new() -> Self {
        let mut a = Self {
            pixels: vec![0; (ATLAS_SIZE * ATLAS_SIZE) as usize],
            cursor_x: PAD,
            cursor_y: PAD,
            row_h: 0,
            revision: 0,
            generation: 1,
            replacement: [0; 4],
        };
        a.reserve_replacement();
        a
    }

    fn reserve_replacement(&mut self) {
        let boxed = replacement_box();
        self.replacement = self
            .insert(REPLACEMENT_W, REPLACEMENT_H, &boxed)
            .unwrap_or([0; 4]);
    }

    fn clear(&mut self) {
        self.pixels.fill(0);
        self.cursor_x = PAD;
        self.cursor_y = PAD;
        self.row_h = 0;
        self.revision += 1;
        self.generation += 1;
        self.reserve_replacement();
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn replacement_uv(&self) -> [u16; 4] {
        self.replacement
    }

    fn insert(&mut self, w: u32, h: u32, coverage: &[u8]) -> Result<[u16; 4], AtlasFull> {
        if self.cursor_x + w + PAD > ATLAS_SIZE {
            self.cursor_x = PAD;
            self.cursor_y += self.row_h + PAD;
            self.row_h = 0;
        }
        if self.cursor_y + h + PAD > ATLAS_SIZE || w + 2 * PAD > ATLAS_SIZE {
            return Err(AtlasFull);
        }
        let (x0, y0) = (self.cursor_x, self.cursor_y);
        for row in 0..h {
            let dst = ((y0 + row) * ATLAS_SIZE + x0) as usize;
            let src = (row * w) as usize;
            self.pixels[dst..dst + w as usize].copy_from_slice(&coverage[src..src + w as usize]);
        }
        self.cursor_x += w + PAD;
        self.row_h = self.row_h.max(h);
        self.revision += 1;
        Ok([x0 as u16, y0 as u16, (x0 + w) as u16, (y0 + h) as u16])
    }

    pub fn used_rows(&self) -> u32 {
        self.cursor_y + self.row_h + PAD
    }
}

pub struct TextSystem {
    fonts: [Font; 2],
    fallback: OnceCell<Option<FallbackFonts>>,
    cache: HashMap<(Weight, u32, char), AtlasGlyph>,
    atlas: GlyphAtlas,
    overflowed: bool,
    scale_key: u32,
}

fn quantize(px: f32) -> u32 {
    (px * 4.0).round() as u32
}

impl Default for TextSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl TextSystem {
    pub fn new() -> Self {
        let load = |bytes: &[u8]| {
            Font::from_bytes(
                bytes,
                FontSettings {
                    scale: 64.0,
                    ..FontSettings::default()
                },
            )
            .expect("embedded Inter parses")
        };
        Self {
            fonts: [load(INTER_REGULAR), load(INTER_SEMIBOLD)],
            fallback: OnceCell::new(),
            cache: HashMap::with_capacity(1024),
            atlas: GlyphAtlas::new(),
            overflowed: false,
            scale_key: 0,
        }
    }

    pub fn atlas(&self) -> &GlyphAtlas {
        &self.atlas
    }

    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    pub fn start_generation(&mut self) {
        self.cache.clear();
        self.atlas.clear();
        self.overflowed = false;
    }

    pub fn set_scale(&mut self, scale: f32) {
        let key = quantize(scale * 64.0);
        if key != self.scale_key {
            if self.scale_key != 0 {
                self.start_generation();
            }
            self.scale_key = key;
        }
    }

    fn font(&self, weight: Weight) -> &Font {
        match weight {
            Weight::Regular => &self.fonts[0],
            Weight::Semibold => &self.fonts[1],
        }
    }

    fn fallback(&self) -> Option<&FallbackFonts> {
        self.fallback.get_or_init(load_fallback_fonts).as_ref()
    }

    fn has_inter_glyph(&self, weight: Weight, c: char) -> bool {
        c == ' ' || self.font(weight).lookup_glyph_index(c) != 0
    }

    pub fn has_glyph(&self, weight: Weight, c: char) -> bool {
        self.has_inter_glyph(weight, c)
            || self
                .fallback()
                .is_some_and(|f| f.pick(weight).lookup_glyph_index(c) != 0)
    }

    pub fn missing_glyphs(&self, text: &str) -> Vec<char> {
        let mut out: Vec<char> = text
            .chars()
            .filter(|&c| {
                !self.has_glyph(Weight::Regular, c) || !self.has_glyph(Weight::Semibold, c)
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    pub fn line_metrics(&self, weight: Weight, px: f32) -> (f32, f32) {
        let m = self
            .font(weight)
            .horizontal_line_metrics(px)
            .expect("Inter has horizontal metrics");
        (m.ascent, m.descent)
    }

    pub fn glyph(&mut self, weight: Weight, px: f32, c: char) -> AtlasGlyph {
        let key = (weight, quantize(px), c);
        if let Some(g) = self.cache.get(&key) {
            return *g;
        }
        let (metrics, coverage) = {
            let inter = self.font(weight);
            let font = if self.has_inter_glyph(weight, c) {
                inter
            } else {
                self.fallback()
                    .map(|f| f.pick(weight))
                    .filter(|f| f.lookup_glyph_index(c) != 0)
                    .unwrap_or(inter)
            };
            font.rasterize(c, key.1 as f32 / 4.0)
        };
        if metrics.width == 0 || metrics.height == 0 {
            let g = AtlasGlyph {
                uv: [0; 4],
                xmin: metrics.xmin,
                ymin: metrics.ymin,
                advance: metrics.advance_width,
            };
            self.cache.insert(key, g);
            return g;
        }
        match self
            .atlas
            .insert(metrics.width as u32, metrics.height as u32, &coverage)
        {
            Ok(uv) => {
                let g = AtlasGlyph {
                    uv,
                    xmin: metrics.xmin,
                    ymin: metrics.ymin,
                    advance: metrics.advance_width,
                };
                self.cache.insert(key, g);
                g
            }
            Err(AtlasFull) => {
                self.overflowed = true;
                AtlasGlyph {
                    uv: self.atlas.replacement,
                    xmin: 0,
                    ymin: 0,
                    advance: metrics.advance_width.max(REPLACEMENT_W as f32),
                }
            }
        }
    }

    fn tabular_advance(&mut self, weight: Weight, px: f32) -> f32 {
        let mut best: f32 = 0.0;
        for d in '0'..='9' {
            best = best.max(self.glyph(weight, px, d).advance);
        }
        best
    }

    fn kern(&self, weight: Weight, px: f32, a: char, b: char) -> f32 {
        if !self.has_inter_glyph(weight, a) || !self.has_inter_glyph(weight, b) {
            return 0.0;
        }
        self.font(weight).horizontal_kern(a, b, px).unwrap_or(0.0)
    }

    pub fn measure(&mut self, text: &str, weight: Weight, px: f32, tabular: bool) -> f32 {
        self.layout(text, weight, px, tabular, 0.0, 0.0, |_| {})
    }

    #[expect(clippy::too_many_arguments)]
    pub fn layout(
        &mut self,
        text: &str,
        weight: Weight,
        px: f32,
        tabular: bool,
        x: f32,
        baseline: f32,
        mut emit: impl FnMut(PlacedGlyph),
    ) -> f32 {
        let tab = if tabular {
            self.tabular_advance(weight, px)
        } else {
            0.0
        };
        let mut pen = x;
        let mut prev: Option<char> = None;
        for c in text.chars() {
            if let Some(p) = prev
                && !(tabular && p.is_ascii_digit() && c.is_ascii_digit())
            {
                pen += self.kern(weight, px, p, c);
            }
            let g = self.glyph(weight, px, c);
            let (advance, shift) = if tabular && c.is_ascii_digit() {
                (tab, (tab - g.advance) * 0.5)
            } else {
                (g.advance, 0.0)
            };
            if g.uv[2] > g.uv[0] {
                let h = (g.uv[3] - g.uv[1]) as i32;
                emit(PlacedGlyph {
                    x: (pen + shift).round() as i32 + g.xmin,
                    y: baseline.round() as i32 - g.ymin - h,
                    uv: g.uv,
                });
            }
            pen += advance;
            prev = Some(c);
        }
        pen - x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabular_digits_share_one_advance() {
        let mut t = TextSystem::new();
        let a = t.measure("1111", Weight::Semibold, 28.0, true);
        let b = t.measure("8888", Weight::Semibold, 28.0, true);
        assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        let pa = t.measure("1111", Weight::Semibold, 28.0, false);
        let pb = t.measure("8888", Weight::Semibold, 28.0, false);
        assert!(
            (pa - pb).abs() > 1.0,
            "Inter digits are proportional by default: {pa} vs {pb}"
        );
    }

    #[test]
    fn glyphs_are_cached_once_per_size() {
        let mut t = TextSystem::new();
        t.measure("Compatibility Runtime", Weight::Semibold, 64.0, false);
        let rev = t.atlas().revision();
        t.measure("Compatibility Runtime", Weight::Semibold, 64.0, false);
        assert_eq!(rev, t.atlas().revision());
        t.measure("Compatibility Runtime", Weight::Semibold, 128.0, false);
        assert!(t.atlas().revision() > rev);
    }

    #[test]
    fn ascii_and_badge_punctuation_exist_in_both_weights() {
        let t = TextSystem::new();
        let ascii: String = (' '..='~').collect();
        assert!(t.missing_glyphs(&ascii).is_empty());
        assert!(t.missing_glyphs("·×~→%·").is_empty());
    }

    #[test]
    fn atlas_reports_full_instead_of_overwriting() {
        let mut a = GlyphAtlas::new();
        let big = vec![255u8; 1000 * 1000];
        assert!(a.insert(1000, 1000, &big).is_ok());
        assert!(a.insert(1000, 1000, &big).is_ok());
        assert!(a.insert(1000, 1000, &big).is_ok());
        assert!(a.insert(1000, 1000, &big).is_ok());
        assert_eq!(a.insert(1000, 1000, &big), Err(AtlasFull));
    }

    #[test]
    fn a_full_atlas_draws_the_replacement_box_and_a_new_generation_recovers() {
        let mut t = TextSystem::new();
        let mut px = 40.0;
        while !t.overflowed() {
            t.measure(
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                Weight::Semibold,
                px,
                false,
            );
            px += 7.25;
        }
        let rep = t.atlas().replacement_uv();
        assert!(rep[2] > rep[0] && rep[3] > rep[1]);
        let mut seen = Vec::new();
        t.layout("Q", Weight::Regular, px + 500.0, false, 0.0, 100.0, |g| {
            seen.push(g.uv)
        });
        assert_eq!(seen, vec![rep]);
        let generation = t.atlas().generation();
        t.start_generation();
        assert!(!t.overflowed());
        assert_eq!(t.atlas().generation(), generation + 1);
        let mut fresh = Vec::new();
        t.layout("Q", Weight::Regular, 40.0, false, 0.0, 100.0, |g| {
            fresh.push(g.uv)
        });
        assert_eq!(fresh.len(), 1);
        assert_ne!(fresh[0], rep);
    }

    #[test]
    fn a_dpi_change_starts_a_new_generation() {
        let mut t = TextSystem::new();
        t.set_scale(1.0);
        t.measure("Graphics", Weight::Semibold, 28.0, false);
        let g0 = t.atlas().generation();
        t.set_scale(1.0);
        assert_eq!(t.atlas().generation(), g0);
        t.set_scale(2.0);
        assert_eq!(t.atlas().generation(), g0 + 1);
    }
}
