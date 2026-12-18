use larp_ui::hits::Part;
use larp_ui::primitives::{Rect, SLOT_CORNER, SLOT_MIDDLE, SLOT_TOP, Shape};
use larp_ui::theme::{Rgba, TypeToken, ty, vd};
use larp_ui::views::{Painter, SHEET_MAX_W, SHEET_MIN_W};

use crate::bundle;
use crate::conflict::ConflictSet;
use crate::host::{DisplayInfo, ToastKind};
use crate::i18n::{tr, write_tf};
use crate::input::Device;
use crate::line::Line;
use crate::restart::PendingSet;
use crate::settings::{Control, Rows, SETTING_COUNT, SettingId, Settings, Tab, When};
use crate::shell::{UndoRecord, ViewMode, node};
use crate::telemetry::{FgHealth, PerfStats, PerfStatus, SPARK_FRAMES};

pub const ROW_H: f32 = 64.0;
pub const ROWS_TOP: f32 = 192.0;
pub const HUD_MARGIN: f32 = 28.0;
pub const HUD_COMPACT_H: f32 = 44.0;
pub const HUD_EXPANDED_W: f32 = 420.0;
pub const HUD_EXPANDED_H: f32 = 340.0;
pub const SPARK_MS_RANGE: f32 = 25.0;
pub const VRAM_AMBER: f32 = 0.85;
pub const VRAM_CORAL: f32 = 0.93;
pub const BADGE_LABEL: &str = "Dusk Settings";
pub const MENU_KEYS: &str = "F10";
pub const MENU_KEYS_WITH_CHORD: &str = "F10 / Start+Select";
const PAD: f32 = 40.0;
const FOOTER_H: f32 = 64.0;
const BANNER_H: f32 = 76.0;
const CARD_H: f32 = 100.0;
const GAP: f32 = 12.0;
const WHITE: Rgba = Rgba::hex(0xFFFFFF);
const VISIBLE: f32 = 0.002;
const BLURB_H: f32 = 92.0;
const FULL_MENU_H: f32 = 34.0;
pub const FULL_MENU_LABEL: &str = "All Settings (Full Menu)";
const FOOTER_TYPE: TypeToken = TypeToken {
    size: 15.0,
    line: 20.0,
    semibold: true,
};
const PILL_PLATE: f32 = 0.9;
const PILL_TINT: f32 = 0.063;
pub const BOX_FRACTION: f32 = 0.30;
pub const BOX_MARGIN: f32 = 24.0;
pub const OBSIDIAN: Rgba = vd::SURFACE_VOID.with_alpha(224);

pub fn box_width(full_w: f32) -> f32 {
    (full_w * BOX_FRACTION)
        .clamp(SHEET_MIN_W, SHEET_MAX_W)
        .min(full_w - 2.0 * BOX_MARGIN)
        .max(0.0)
}

pub fn delta_label(delta: f32) -> Option<(Line<16>, Rgba)> {
    let n = delta.round();
    if n >= 1.0 {
        let mut l = Line::new();
        let _ = write_tf(&mut l, "+{0} FPS", &[&(n as i32)]);
        Some((l, vd::STATUS_SUCCESS))
    } else if n <= -1.0 {
        let mut l = Line::new();
        let _ = write_tf(&mut l, "-{0} FPS", &[&((-n) as i32)]);
        Some((l, vd::ACCENT_CORAL))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Strong,
    Muted,
    Faint,
}

impl Tone {
    fn color(self) -> Rgba {
        match self {
            Tone::Strong => vd::TEXT_PRIMARY,
            Tone::Muted => vd::TEXT_SECONDARY,
            Tone::Faint => vd::TEXT_TERTIARY,
        }
    }
}

pub fn menu_keys(settings: &Settings) -> &'static str {
    if settings.is_on(SettingId::PadChord) {
        MENU_KEYS_WITH_CHORD
    } else {
        MENU_KEYS
    }
}

pub fn hint_segments(settings: &Settings) -> [(&'static str, Tone); 5] {
    [
        (tr("Graphics: "), Tone::Muted),
        (menu_keys(settings), Tone::Strong),
        ("  ·  ", Tone::Faint),
        (tr("Perf HUD: "), Tone::Muted),
        ("F9", Tone::Strong),
    ]
}

pub fn hint_text(settings: &Settings) -> Line<64> {
    let mut l = Line::new();
    for (s, _) in hint_segments(settings) {
        let _ = core::fmt::Write::write_str(&mut l, s);
    }
    l
}

pub fn restart_banner_lines(n: u32) -> (Line<64>, &'static str) {
    let mut head = Line::new();
    if n == 1 {
        let _ = write_tf(&mut head, "1 setting needs a game restart to apply", &[]);
    } else {
        let _ = write_tf(
            &mut head,
            "{0} settings need a game restart to apply",
            &[&n],
        );
    }
    (head, tr("Keep playing or Restart later"))
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub t: f64,
    pub reduce_motion: bool,
    pub settings: Settings,
    pub effective: [When; SETTING_COUNT],
    pub locked: u32,
    pub display: DisplayInfo,
    pub sheet: f32,
    pub sheet_open: bool,
    pub tab: Tab,
    pub tab_pos: f32,
    pub mode: ViewMode,
    pub mode_pos: f32,
    pub rows: Rows,
    pub hover: Option<usize>,
    pub focus_visible: bool,
    pub fps_delta: Option<f32>,
    pub focus: usize,
    pub focus_y: f32,
    pub flash: [f32; SETTING_COUNT],
    pub conflicts: ConflictSet,
    pub pending: PendingSet,
    pub banner: bool,
    pub hud_vis: f32,
    pub hud_morph: f32,
    pub stats: PerfStats,
    pub spark: [f32; SPARK_FRAMES],
    pub spark_n: usize,
    pub status: PerfStatus,
    pub hint: f32,
    pub notice: f32,
    pub notice_kind: ToastKind,
    pub undo_live: bool,
    pub fixed: UndoRecord,
    pub badge: f32,
    pub device: Device,
}

impl View {
    fn motion(&self) -> f32 {
        if self.reduce_motion { 0.0 } else { 1.0 }
    }

    fn sheet_visible_w(&self, fw: f32) -> f32 {
        let lane = box_width(fw) + BOX_MARGIN;
        if self.sheet <= VISIBLE {
            0.0
        } else if self.reduce_motion {
            lane
        } else {
            lane * self.sheet.clamp(0.0, 1.0)
        }
    }

    pub(crate) fn explained(&self) -> Option<SettingId> {
        let rows = self.rows.as_slice();
        if !self.sheet_open {
            return None;
        }
        self.hover
            .or(Some(self.focus))
            .and_then(|i| rows.get(i).copied())
    }
}

fn faded(c: Rgba, f: f32) -> Rgba {
    c.with_alpha((c.a as f32 * f.clamp(0.0, 1.0)).round() as u8)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::new(
        lerp(a.x, b.x, t),
        lerp(a.y, b.y, t),
        lerp(a.w, b.w, t),
        lerp(a.h, b.h, t),
    )
}

pub fn overlay(p: &mut Painter, v: &View) {
    p.set_screen_origin();
    let fw = p.full_w();
    if v.sheet > VISIBLE {
        p.begin_slot(SLOT_MIDDLE);
        sheet(p, v);
    }
    if v.hud_vis > VISIBLE {
        p.begin_slot(SLOT_CORNER);
        hud(p, v);
    }
    if v.hint > VISIBLE || v.notice > VISIBLE || v.badge > VISIBLE {
        p.begin_slot(SLOT_TOP);
        let sheet_w = v.sheet_visible_w(fw);
        let lane = ToastLane {
            center: (fw - sheet_w) * 0.5,
            avoid: hud_footprint(p, v),
        };
        if v.hint > VISIBLE {
            hint_toast(p, v, lane);
        }
        if v.notice > VISIBLE {
            notice_toast(p, v, lane);
        }
        if v.badge > VISIBLE {
            pause_badge(p, v);
        }
    }
    p.set_opacity(1.0);
}

fn sheen_line(p: &mut Painter, r: Rect, strength: f32) {
    let edge = faded(WHITE, 0.0);
    let mid = faded(WHITE, strength);
    p.gradient(Rect::new(r.x, r.y, r.w, 1.0), [edge, mid, edge], 90.0, 0.0);
}

fn sheet(p: &mut Painter, v: &View) {
    let (fw, fh) = (p.full_w(), p.full_h());
    let sw = box_width(fw);
    let level = v.sheet.clamp(0.0, 1.0);
    let slide = (1.0 - v.sheet.min(1.02)) * (sw + BOX_MARGIN) * v.motion();
    let sheet = Rect::new(
        fw - BOX_MARGIN - sw + slide,
        BOX_MARGIN,
        sw,
        (fh - 2.0 * BOX_MARGIN).max(0.0),
    );

    p.set_opacity(1.0);
    p.hit(node::SCRIM, Part::Button, Rect::new(0.0, 0.0, fw, fh));
    p.set_opacity(if v.reduce_motion {
        level
    } else {
        (level * 2.5).min(1.0)
    });
    let radius = vd::RADIUS_L * 1.4;
    p.glass(sheet, OBSIDIAN, [radius; 4], 0.08);
    p.border(sheet, vd::BORDER_HAIRLINE, 1.0, radius, None);
    p.gradient(
        Rect::new(sheet.x, sheet.y + radius, 1.0, sheet.h * 0.6),
        [faded(WHITE, 0.30), faded(WHITE, 0.10), faded(WHITE, 0.0)],
        180.0,
        0.0,
    );
    p.hit(node::SHEET, Part::Row, sheet);
    p.push_clip(sheet);

    let x = sheet.x + PAD;
    let right = sheet.right() - PAD;
    header(p, v, x, right);
    tabs(p, v, x, right);

    let footer_top = sheet.bottom() - FOOTER_H;
    let full_menu_y = footer_top - GAP - FULL_MENU_H;
    let banner_y = full_menu_y - GAP - BANNER_H;
    let mut stack_top = full_menu_y;
    if v.banner {
        stack_top = banner_y;
    }
    let card_y = stack_top - GAP - CARD_H;
    if !v.conflicts.is_empty() {
        stack_top = card_y;
    }
    let explained = v.explained();
    let blurb_y = stack_top - GAP - BLURB_H;
    if explained.is_some() {
        stack_top = blurb_y;
    }

    p.push_clip(Rect::new(
        sheet.x,
        ROWS_TOP - 4.0,
        sw,
        stack_top - ROWS_TOP - 4.0,
    ));
    let scroll = row_scroll(v.focus_y, v.rows.len(), stack_top - 8.0 - ROWS_TOP);
    rows(p, v, x, right, scroll);
    p.pop_clip();

    if let Some(id) = explained {
        blurb_card(
            p,
            id,
            Rect::new(x - 12.0, blurb_y, right - x + 24.0, BLURB_H),
        );
    }
    if !v.conflicts.is_empty() {
        conflict_card(p, v, Rect::new(x - 12.0, card_y, right - x + 24.0, CARD_H));
    }
    if v.banner {
        restart_banner(
            p,
            v,
            Rect::new(x - 12.0, banner_y, right - x + 24.0, BANNER_H),
        );
    }
    let half = (right - x + 24.0 - GAP) * 0.5;
    full_menu_button(p, v, Rect::new(x - 12.0, full_menu_y, half, FULL_MENU_H));
    bundle_button(
        p,
        v,
        Rect::new(x - 12.0 + half + GAP, full_menu_y, half, FULL_MENU_H),
    );
    p.rect(
        Rect::new(x, footer_top, right - x, 1.0),
        vd::BORDER_HAIRLINE,
        0.0,
    );
    glyph_bar(p, v, x, footer_top + FOOTER_H * 0.5);
    p.pop_clip();
}

fn full_menu_button(p: &mut Painter, v: &View, r: Rect) {
    footer_button(
        p,
        v,
        r,
        v.rows.len() + v.banner as usize,
        FULL_MENU_LABEL,
        node::FULL_MENU,
    );
}

fn bundle_button(p: &mut Painter, v: &View, r: Rect) {
    footer_button(
        p,
        v,
        r,
        v.rows.len() + v.banner as usize + 1,
        bundle::BUTTON_LABEL,
        node::BUG_BUNDLE,
    );
}

fn footer_button(p: &mut Painter, v: &View, r: Rect, slot: usize, label: &str, node: u32) {
    let label = tr(label);
    if v.sheet_open && v.focus_visible && v.focus == slot {
        focus_frame(p, r);
    } else {
        p.rect(r, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_PILL);
        p.border(r, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    }
    p.text_center(
        label,
        r.x + r.w * 0.5,
        r.y + r.h * 0.5 + 5.0,
        FOOTER_TYPE,
        vd::TEXT_PRIMARY,
    );
    p.hit(node, Part::Button, r);
}

/// How far the rows scroll up so the focused one shows whole in `view_h`; none while every row fits.
pub fn row_scroll(focus_y: f32, rows: usize, view_h: f32) -> f32 {
    let content = rows as f32 * ROW_H - 6.0;
    let max = (content - view_h).max(0.0);
    (focus_y + ROW_H - 6.0 - view_h).clamp(0.0, max)
}

fn header(p: &mut Painter, v: &View, x: f32, right: f32) {
    p.text(
        tr("DUSK SETTINGS"),
        x,
        54.0,
        ty::OVERLINE,
        vd::ACCENT_CYAN,
        false,
    );
    p.text(
        tr("Graphics"),
        x,
        88.0,
        ty::TITLE_L,
        vd::TEXT_PRIMARY,
        false,
    );
    let rate_left = rate_badge(p, v, right, 114.0);
    let long = display_line(&v.display, true);
    let fits = x + p.measure(long.as_str(), ty::CAPTION, true) + GAP <= rate_left;
    let line = if fits {
        long
    } else {
        display_line(&v.display, false)
    };
    p.text(
        line.as_str(),
        x,
        114.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        true,
    );

    let labels = [tr("Simple"), tr("Advanced")];
    let seg_w = 104.0;
    let seg = Rect::new(right - seg_w * 2.0, 58.0, seg_w * 2.0, 38.0);
    p.rect(seg, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_PILL);
    p.border(seg, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_PILL, None);
    let knob = Rect::new(
        seg.x + 3.0 + seg_w * v.mode_pos.clamp(0.0, 1.0),
        seg.y + 3.0,
        seg_w - 6.0,
        seg.h - 6.0,
    );
    p.rect(knob, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    p.border(knob, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    for (i, label) in labels.iter().enumerate() {
        let active = (i == 1) == (v.mode == ViewMode::Advanced);
        let color = if active {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        let cx = seg.x + seg_w * (i as f32 + 0.5);
        p.text_center(label, cx, seg.y + 25.0, ty::CAPTION, color);
        let id = if i == 0 {
            node::MODE_SIMPLE
        } else {
            node::MODE_ADVANCED
        };
        p.hit(
            id,
            Part::Button,
            Rect::new(seg.x + seg_w * i as f32, seg.y, seg_w, seg.h),
        );
    }
}

fn display_line(d: &DisplayInfo, long: bool) -> Line<96> {
    let sync = tr(if d.vrr { "VRR" } else { "Fixed" });
    let mut line = Line::new();
    match (long, d.hdr) {
        (false, _) => {
            let _ = write_tf(
                &mut line,
                "{0} × {1} · {2} Hz",
                &[&d.width, &d.height, &d.refresh_hz],
            );
        }
        (true, true) => {
            let _ = write_tf(
                &mut line,
                "{0} × {1} · {2} Hz {3} · HDR {4} nits",
                &[&d.width, &d.height, &d.refresh_hz, &sync, &d.peak_nits],
            );
        }
        (true, false) => {
            let _ = write_tf(
                &mut line,
                "{0} × {1} · {2} Hz {3} · SDR",
                &[&d.width, &d.height, &d.refresh_hz, &sync],
            );
        }
    }
    line
}

fn rate_badge(p: &mut Painter, v: &View, right: f32, baseline: f32) -> f32 {
    let mut edge = right;
    if let Some((label, color)) = v.fps_delta.and_then(delta_label) {
        let w = p.measure(label.as_str(), ty::CAPTION, true) + 20.0;
        let pill = Rect::new(right - w, baseline - 17.0, w, 24.0);
        p.rect(pill, faded(vd::SURFACE_VOID, PILL_PLATE), vd::RADIUS_PILL);
        p.rect(pill, faded(color, PILL_TINT), vd::RADIUS_PILL);
        p.text(
            label.as_str(),
            pill.x + 10.0,
            baseline,
            ty::CAPTION,
            color,
            true,
        );
        edge = pill.x - 8.0;
    }
    p.text_right(
        rate_line(&v.stats).as_str(),
        edge,
        baseline,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        true,
    )
}

fn blurb_card(p: &mut Painter, id: SettingId, r: Rect) {
    p.rect(r, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_M);
    p.border(r, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_M, None);
    p.push_clip(r);
    let spec = id.spec();
    let x = r.x + 16.0;
    p.text(
        spec.display_label(),
        x,
        r.y + 28.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    p.text(
        spec.display_blurb(0),
        x,
        r.y + 52.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );
    p.text(
        spec.display_blurb(1),
        x,
        r.y + 74.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );
    p.pop_clip();
}

fn tabs(p: &mut Painter, v: &View, x: f32, right: f32) {
    let y = 132.0;
    let h = 42.0;
    let inner = right - x;
    let mut widths = [0.0f32; 4];
    for (i, tab) in Tab::ALL.iter().enumerate() {
        widths[i] = p.measure(tab.label(), ty::LABEL, false) + 24.0;
    }
    let extra = ((inner - widths.iter().sum::<f32>()) / 4.0).max(0.0);
    let mut xs = [0.0f32; 5];
    xs[0] = x;
    for i in 0..4 {
        widths[i] += extra;
        xs[i + 1] = xs[i] + widths[i];
    }
    let bar = Rect::new(x, y, inner, h);
    p.rect(bar, faded(vd::SURFACE_BASE, 0.85), vd::RADIUS_PILL);
    let pos = v.tab_pos.clamp(0.0, 3.0);
    let (i0, frac) = (pos.floor() as usize, pos.fract());
    let i1 = (i0 + 1).min(3);
    let ix = lerp(xs[i0], xs[i1], frac);
    let iw = lerp(widths[i0], widths[i1], frac);
    p.rect(
        Rect::new(ix + 3.0, y + 3.0, iw - 6.0, h - 6.0),
        vd::SURFACE_HOVER,
        vd::RADIUS_PILL,
    );
    p.gradient(
        Rect::new(ix + iw * 0.5 - 16.0, y + h - 7.0, 32.0, 3.0),
        vd::SUNSET_STOPS,
        90.0,
        1.5,
    );
    for (i, tab) in Tab::ALL.iter().enumerate() {
        let color = if *tab == v.tab {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        p.text_center(
            tab.label(),
            xs[i] + widths[i] * 0.5,
            y + 27.0,
            ty::LABEL,
            color,
        );
        p.hit(
            node::TAB_BASE + i as u32,
            Part::Tab,
            Rect::new(xs[i], y, widths[i], h),
        );
    }
}

const LOCKED: &str = "Set at launch";

fn when_color(w: When) -> Rgba {
    match w {
        When::Now => vd::STATUS_SUCCESS,
        When::Reset => vd::STATUS_INFO,
        When::Start => vd::STATUS_WARNING,
    }
}

fn octagon(p: &mut Painter, x: f32, cy: f32, size: f32) {
    p.shape(
        Rect::new(x, cy - size * 0.5, size, size),
        Shape::Octagon,
        vd::STATUS_DANGER,
    );
    let bar = (size * 0.11).max(2.0);
    p.rect(
        Rect::new(x + (size - bar) * 0.5, cy - size * 0.28, bar, size * 0.36),
        vd::TEXT_PRIMARY,
        1.0,
    );
    p.rect(
        Rect::new(x + (size - bar) * 0.5, cy + size * 0.16, bar, bar),
        vd::TEXT_PRIMARY,
        1.0,
    );
}

fn focus_frame(p: &mut Painter, r: Rect) {
    p.rect(r, vd::FOCUS_FILL, vd::RADIUS_M);
    p.border(
        r,
        vd::FOCUS_RING,
        2.0,
        vd::RADIUS_M,
        Some((vd::FOCUS_GLOW, 12.0)),
    );
}

fn rows(p: &mut Painter, v: &View, x: f32, right: f32, scroll: f32) {
    let inner = right - x;
    let n = v.rows.len();
    let ring = v.sheet_open && v.focus_visible && v.focus < n;
    if ring {
        let fy = ROWS_TOP + v.focus_y.clamp(0.0, (n - 1) as f32 * ROW_H) - scroll;
        focus_frame(p, Rect::new(x - 16.0, fy, inner + 32.0, ROW_H - 6.0));
    }
    for (i, &id) in v.rows.as_slice().iter().enumerate() {
        let y = ROWS_TOP + i as f32 * ROW_H - scroll;
        if y + ROW_H < ROWS_TOP - 4.0 {
            continue;
        }
        let row = Rect::new(x - 16.0, y, inner + 32.0, ROW_H - 6.0);
        let focused = ring && i == v.focus;
        let hovered = v.sheet_open && v.hover == Some(i);
        if hovered && !focused {
            p.rect(row, vd::SURFACE_HOVER, vd::RADIUS_M);
        }
        let flash = v.flash[id.index()];
        if flash > 0.01 {
            p.border(
                row,
                faded(vd::ACCENT_CYAN, 0.95 * flash),
                2.0,
                vd::RADIUS_M,
                Some((faded(vd::ACCENT_CYAN, 0.3 * flash), 10.0)),
            );
        } else if i + 1 < n
            && !focused
            && !hovered
            && !(ring && i + 1 == v.focus)
            && v.hover != Some(i + 1)
        {
            p.rect(
                Rect::new(x, row.bottom() + 2.0, inner, 1.0),
                faded(vd::BORDER_HAIRLINE, 0.7),
                0.0,
            );
        }
        let spec = id.spec();
        let lw = p.text(
            spec.display_label(),
            x,
            y + 27.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            false,
        );
        if v.conflicts.involves(id) {
            octagon(p, x + lw + 10.0, y + 21.0, 18.0);
        }
        let locked = v.locked & 1 << id.index() != 0;
        let when = v.effective[id.index()];
        let (wc, badge) = if locked {
            (vd::TEXT_TERTIARY, tr(LOCKED))
        } else {
            (when_color(when), when.badge())
        };
        p.rect(Rect::new(x + 1.0, y + 39.0, 6.0, 6.0), wc, vd::RADIUS_PILL);
        p.text(badge, x + 13.0, y + 46.0, ty::OVERLINE, wc, false);

        let cy = y + 27.0;
        let value_color = if focused || hovered {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        let n = node::ROW_BASE + id.index() as u32;
        p.hit(n, Part::Label, row);
        match spec.control {
            _ if locked => {
                p.text_right(
                    v.settings.display_label(id),
                    right,
                    cy + 6.0,
                    ty::LABEL,
                    vd::TEXT_TERTIARY,
                    false,
                );
            }
            Control::Toggle => {
                let track = toggle(p, right, cy, v.settings.is_on(id));
                p.hit(n, Part::Toggle, arrow_target(track, row));
            }
            Control::Choice => {
                let (left, right_arrow) =
                    stepper(p, right, cy, v.settings.display_label(id), value_color);
                p.hit(n, Part::StepLeft, arrow_target(left, row));
                p.hit(n, Part::StepRight, arrow_target(right_arrow, row));
            }
            Control::Slider => {
                let (track, knob_x) = slider(p, right, cy, &v.settings, id, value_color);
                let left = track.x - ARROW_PAD;
                let end = track.right() + ARROW_PAD;
                p.hit(
                    n,
                    Part::StepLeft,
                    Rect::new(left, row.y, knob_x - left, row.h),
                );
                p.hit(
                    n,
                    Part::StepRight,
                    Rect::new(knob_x, row.y, end - knob_x, row.h),
                );
            }
        }
    }
}

const ARROW_PAD: f32 = 6.0;

fn arrow_target(painted: Rect, row: Rect) -> Rect {
    Rect::new(
        painted.x - ARROW_PAD,
        row.y,
        painted.w + 2.0 * ARROW_PAD,
        row.h,
    )
}

fn toggle(p: &mut Painter, right: f32, cy: f32, on: bool) -> Rect {
    let track = Rect::new(right - 52.0, cy - 14.0, 52.0, 28.0);
    if on {
        p.gradient(
            track,
            vd::SUNSET_STOPS,
            vd::SUNSET_ANGLE_DEG,
            vd::RADIUS_PILL,
        );
    } else {
        p.rect(track, vd::SURFACE_HOVER, vd::RADIUS_PILL);
        p.border(track, vd::BORDER_CONTROL, 1.0, vd::RADIUS_PILL, None);
    }
    let kx = if on { track.x + 28.0 } else { track.x + 4.0 };
    let knob = if on {
        vd::TEXT_PRIMARY
    } else {
        vd::TEXT_SECONDARY
    };
    p.rect(Rect::new(kx, cy - 10.0, 20.0, 20.0), knob, vd::RADIUS_PILL);
    track
}

fn stepper(p: &mut Painter, right: f32, cy: f32, value: &str, color: Rgba) -> (Rect, Rect) {
    let right_arrow = Rect::new(right - 9.0, cy - 7.0, 9.0, 14.0);
    p.shape(right_arrow, Shape::TriangleRight, vd::TEXT_SECONDARY);
    let x = p.text_right(value, right - 22.0, cy + 6.0, ty::LABEL, color, false);
    let left_arrow = Rect::new(x - 22.0, cy - 7.0, 9.0, 14.0);
    p.shape(left_arrow, Shape::TriangleLeft, vd::TEXT_SECONDARY);
    (left_arrow, right_arrow)
}

fn slider(
    p: &mut Painter,
    right: f32,
    cy: f32,
    s: &Settings,
    id: SettingId,
    color: Rgba,
) -> (Rect, f32) {
    let label = s.display_label(id);
    let tw = p.measure(label, ty::LABEL, true);
    let value_x = right - tw.max(84.0);
    p.text(label, value_x, cy + 6.0, ty::LABEL, color, true);
    let w = 150.0;
    let x = value_x - 18.0 - w;
    let steps = id.spec().options.len().saturating_sub(1).max(1) as f32;
    let f = s.get(id) as f32 / steps;
    let d = id.spec().default as f32 / steps;
    p.rect(
        Rect::new(x, cy - 3.0, w, 6.0),
        vd::SURFACE_HOVER,
        vd::RADIUS_PILL,
    );
    p.rect(
        Rect::new(x, cy - 3.0, w * f, 6.0),
        vd::ACCENT_CYAN,
        vd::RADIUS_PILL,
    );
    p.rect(
        Rect::new(x + w * d - 1.0, cy - 9.0, 2.0, 18.0),
        vd::TEXT_TERTIARY,
        1.0,
    );
    let kx = x + w * f;
    p.rect(
        Rect::new(kx - 9.0, cy - 9.0, 18.0, 18.0),
        vd::TEXT_PRIMARY,
        vd::RADIUS_PILL,
    );
    (Rect::new(x, cy - 3.0, w, 6.0), kx)
}

fn conflict_card(p: &mut Painter, v: &View, r: Rect) {
    let Some(c) = v.conflicts.first() else {
        return;
    };
    p.rect(r, faded(vd::SURFACE_VOID, 0.55), vd::RADIUS_M);
    p.rect(r, faded(vd::STATUS_DANGER, 0.10), vd::RADIUS_M);
    p.border(r, faded(vd::STATUS_DANGER, 0.55), 1.0, vd::RADIUS_M, None);
    octagon(p, r.x + 18.0, r.y + 30.0, 24.0);
    let more = v.conflicts.count().saturating_sub(1);
    let mut title: Line<80> = Line::new();
    if more > 0 {
        let _ = write_tf(&mut title, "{0} · +{1} more", &[&c.title(), &more]);
    } else {
        let _ = write_tf(&mut title, "{0}", &[&c.title()]);
    }
    p.text(
        title.as_str(),
        r.x + 54.0,
        r.y + 36.0,
        ty::LABEL,
        vd::STATUS_DANGER_TEXT,
        false,
    );
    let why_x = r.x + 54.0;
    let ww = p.text(
        tr("Why?"),
        why_x,
        r.y + 72.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    p.text(
        c.why(),
        why_x + ww + 8.0,
        r.y + 72.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );

    let label = tr("Auto-Fix");
    let lw = p.measure(label, ty::LABEL, false);
    let pill = Rect::new(r.right() - 16.0 - lw - 32.0, r.y + 12.0, lw + 32.0, 36.0);
    p.border(
        pill,
        faded(vd::ACCENT_CYAN, 0.0),
        1.0,
        vd::RADIUS_PILL,
        Some((faded(vd::ACCENT_CYAN, 0.45), 10.0)),
    );
    p.rect(pill, vd::ACCENT_CYAN, vd::RADIUS_PILL);
    p.text(
        label,
        pill.x + 16.0,
        pill.y + 24.0,
        ty::LABEL,
        vd::ON_ACCENT,
        false,
    );
    let gw = glyph_width(p, v.device, Cue::Fix);
    let gx = pill.x - 10.0 - gw;
    glyph(p, v.device, Cue::Fix, gx, pill.y + 18.0);
    p.hit(
        node::FIX,
        Part::Button,
        Rect::new(
            gx - 4.0,
            pill.y - 4.0,
            pill.right() - gx + 8.0,
            pill.h + 8.0,
        ),
    );
}

fn restart_banner(p: &mut Painter, v: &View, r: Rect) {
    p.rect(r, faded(vd::SURFACE_VOID, 0.62), vd::RADIUS_M);
    p.rect(r, faded(vd::STATUS_WARNING, 0.09), vd::RADIUS_M);
    p.border(r, faded(vd::STATUS_WARNING, 0.55), 1.0, vd::RADIUS_M, None);
    p.restart_icon(r.x + 30.0, r.y + 30.0, 11.0, vd::STATUS_WARNING);
    let (head, tail) = restart_banner_lines(v.pending.count());
    let x = r.x + 56.0;
    p.text(
        head.as_str(),
        x,
        r.y + 32.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    let link_word = tr("Restart later");
    let (lead, link) = tail.split_at(tail.len() - link_word.len());
    let lw = p.text(lead, x, r.y + 58.0, ty::CAPTION, vd::TEXT_SECONDARY, false);
    let lx = x + lw;
    let kw = p.text(link, lx, r.y + 58.0, ty::CAPTION, vd::ACCENT_CYAN, false);
    p.rect(Rect::new(lx, r.y + 62.0, kw, 1.5), vd::ACCENT_CYAN, 0.0);
    let link_r = Rect::new(lx - 8.0, r.y + 40.0, kw + 16.0, 30.0);
    if v.sheet_open && v.focus == v.rows.len() {
        focus_frame(p, link_r);
    }
    p.hit(node::LATER, Part::Button, link_r);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Change,
    Back,
    Fix,
    Mode,
    Tabs,
}

const CUES: [Cue; 5] = [Cue::Change, Cue::Back, Cue::Fix, Cue::Mode, Cue::Tabs];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Face {
    A,
    B,
    X,
    Y,
    Cross,
    Circle,
    Square,
    Triangle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Glyph {
    Face(Face),
    Caps(&'static str, Option<&'static str>),
}

fn glyph_for(device: Device, cue: Cue) -> Glyph {
    match (device, cue) {
        (Device::Xbox, Cue::Change) => Glyph::Face(Face::A),
        (Device::Xbox, Cue::Back) => Glyph::Face(Face::B),
        (Device::Xbox, Cue::Fix) => Glyph::Face(Face::X),
        (Device::Xbox, Cue::Mode) => Glyph::Face(Face::Y),
        (Device::Xbox, Cue::Tabs) => Glyph::Caps("LB", Some("RB")),
        (Device::PlayStation, Cue::Change) => Glyph::Face(Face::Cross),
        (Device::PlayStation, Cue::Back) => Glyph::Face(Face::Circle),
        (Device::PlayStation, Cue::Fix) => Glyph::Face(Face::Square),
        (Device::PlayStation, Cue::Mode) => Glyph::Face(Face::Triangle),
        (Device::PlayStation, Cue::Tabs) => Glyph::Caps("L1", Some("R1")),
        (Device::Keyboard, Cue::Change) => Glyph::Caps("Enter", None),
        (Device::Keyboard, Cue::Back) => Glyph::Caps("Esc", None),
        (Device::Keyboard, Cue::Fix) => Glyph::Caps("X", None),
        (Device::Keyboard, Cue::Mode) => Glyph::Caps("M", None),
        (Device::Keyboard, Cue::Tabs) => Glyph::Caps("Tab", None),
    }
}

const FACE: f32 = 24.0;

fn caps_width(p: &mut Painter, label: &str) -> f32 {
    (p.measure(label, ty::OVERLINE, false) + 14.0).max(26.0)
}

fn glyph_width(p: &mut Painter, device: Device, cue: Cue) -> f32 {
    match glyph_for(device, cue) {
        Glyph::Face(_) => FACE,
        Glyph::Caps(a, None) => caps_width(p, a),
        Glyph::Caps(a, Some(b)) => caps_width(p, a) + 4.0 + caps_width(p, b),
    }
}

fn glyph(p: &mut Painter, device: Device, cue: Cue, x: f32, cy: f32) -> f32 {
    match glyph_for(device, cue) {
        Glyph::Face(f) => {
            face(p, f, x, cy);
            FACE
        }
        Glyph::Caps(a, second) => {
            let mut w = p.keycap(a, x, cy, vd::TEXT_PRIMARY);
            if let Some(b) = second {
                w += 4.0 + p.keycap(b, x + w + 4.0, cy, vd::TEXT_PRIMARY);
            }
            w
        }
    }
}

fn face(p: &mut Painter, f: Face, x: f32, cy: f32) {
    let r = Rect::new(x, cy - FACE * 0.5, FACE, FACE);
    let (cx, s) = (x + FACE * 0.5, FACE * 0.22);
    let letter = |p: &mut Painter, fill: Rgba, c: &str| {
        p.rect(r, fill, vd::RADIUS_PILL);
        p.text_center(c, cx, cy + 5.0, ty::OVERLINE, vd::ON_ACCENT);
    };
    match f {
        Face::A => letter(p, vd::STATUS_SUCCESS, "A"),
        Face::B => letter(p, vd::STATUS_DANGER_TEXT, "B"),
        Face::X => letter(p, vd::STATUS_INFO, "X"),
        Face::Y => letter(p, vd::STATUS_WARNING, "Y"),
        _ => {
            p.rect(r, vd::SURFACE_HOVER, vd::RADIUS_PILL);
            p.border(r, vd::BORDER_CONTROL, 1.0, vd::RADIUS_PILL, None);
            match f {
                Face::Cross => {
                    p.segment([cx - s, cy - s], [cx + s, cy + s], 2.0, vd::STATUS_INFO);
                    p.segment([cx - s, cy + s], [cx + s, cy - s], 2.0, vd::STATUS_INFO);
                }
                Face::Circle => p.border(
                    Rect::new(cx - s, cy - s, s * 2.0, s * 2.0),
                    vd::STATUS_DANGER_TEXT,
                    2.0,
                    vd::RADIUS_PILL,
                    None,
                ),
                Face::Square => p.border(
                    Rect::new(cx - s, cy - s, s * 2.0, s * 2.0),
                    vd::ACCENT_MAGENTA,
                    2.0,
                    1.0,
                    None,
                ),
                _ => {
                    let (a, b, c) = (
                        [cx, cy - s * 1.1],
                        [cx + s * 1.1, cy + s * 0.8],
                        [cx - s * 1.1, cy + s * 0.8],
                    );
                    for (u, w) in [(a, b), (b, c), (c, a)] {
                        p.segment(u, w, 2.0, vd::STATUS_SUCCESS);
                    }
                }
            }
        }
    }
}

fn cue_label(v: &View, cue: Cue) -> &'static str {
    tr(match cue {
        Cue::Change => "Change",
        Cue::Back => "Close",
        Cue::Fix if v.conflicts.is_empty() && v.undo_live => "Undo",
        Cue::Fix => "Auto-Fix",
        Cue::Mode => "Simple / Advanced",
        Cue::Tabs => "Tabs",
    })
}

fn glyph_bar(p: &mut Painter, v: &View, x: f32, cy: f32) {
    let mut cx = x;
    for cue in CUES {
        if cue == Cue::Fix && v.conflicts.is_empty() && !v.undo_live {
            continue;
        }
        cx += glyph(p, v.device, cue, cx, cy) + 8.0;
        cx += p.text(
            cue_label(v, cue),
            cx,
            cy + 5.0,
            ty::CAPTION,
            vd::TEXT_SECONDARY,
            false,
        ) + 22.0;
    }
}

fn chip(p: &mut Painter, x: f32, y: f32, label: &str, fill: Option<Rgba>) -> f32 {
    let w = p.measure(label, ty::OVERLINE, false) + 20.0;
    let r = Rect::new(x, y, w, 24.0);
    match fill {
        Some(c) => p.rect(r, c, vd::RADIUS_PILL),
        None => p.gradient(r, vd::SUNSET_STOPS, vd::SUNSET_ANGLE_DEG, vd::RADIUS_PILL),
    }
    p.text(
        label,
        x + 10.0,
        y + 17.0,
        ty::OVERLINE,
        vd::ON_ACCENT,
        false,
    );
    w
}

struct Chips {
    fg: Line<24>,
    items: [(&'static str, Option<Rgba>); 3],
    len: usize,
}

fn chips(s: &PerfStatus) -> Chips {
    let name = if s.fg_name.is_empty() {
        "FG"
    } else {
        s.fg_name
    };
    let fg = if s.fg == FgHealth::Off {
        Line::new()
    } else {
        Line::format(format_args!("{name} {}×", s.fg_factor))
    };
    let mut out = Chips {
        fg,
        items: [("", None); 3],
        len: 0,
    };
    let mut push = |label: &'static str, c: Rgba| {
        out.items[out.len] = (label, Some(c));
        out.len += 1;
    };
    if !s.upscaler.is_empty() {
        push(s.upscaler, vd::ACCENT_CYAN);
    }
    if s.rt {
        push("RT", vd::STATUS_EXPERIMENTAL);
    }
    if s.hdr {
        push("HDR", vd::STATUS_INFO);
    }
    out
}

fn chips_width(p: &mut Painter, c: &Chips) -> f32 {
    let mut w = 0.0;
    if !c.fg.as_str().is_empty() {
        w += p.measure(c.fg.as_str(), ty::OVERLINE, false) + 26.0;
    }
    for (label, _) in &c.items[..c.len] {
        w += p.measure(label, ty::OVERLINE, false) + 26.0;
    }
    (w - 6.0).max(0.0)
}

fn draw_chips(p: &mut Painter, c: &Chips, x: f32, y: f32) {
    let mut cx = x;
    if !c.fg.as_str().is_empty() {
        cx += chip(p, cx, y, c.fg.as_str(), None) + 6.0;
    }
    for (label, fill) in &c.items[..c.len] {
        cx += chip(p, cx, y, label, *fill) + 6.0;
    }
}

fn rate_line(stats: &PerfStats) -> Line<40> {
    let mut line = Line::new();
    if stats.samples == 0 {
        let _ = write_tf(&mut line, "-- FPS · -- ms", &[]);
    } else {
        let fps = Line::<16>::format(format_args!("{:.0}", stats.fps));
        let ms = Line::<16>::format(format_args!("{:.1}", stats.frame_ms));
        let _ = write_tf(
            &mut line,
            "{0} FPS · {1} ms",
            &[&fps.as_str(), &ms.as_str()],
        );
    }
    line
}

fn health_color(fps: f32) -> Rgba {
    if fps >= 58.0 {
        vd::STATUS_SUCCESS
    } else if fps >= 40.0 {
        vd::STATUS_WARNING
    } else {
        vd::ACCENT_CORAL
    }
}

fn hud_frames(p: &mut Painter, v: &View) -> (Rect, Rect) {
    let drop = (1.0 - v.hud_vis) * -14.0 * v.motion();
    let rate = rate_line(&v.stats);
    let rate_w = p.measure(rate.as_str(), ty::LABEL, true);
    let cw = chips_width(p, &chips(&v.status));
    let compact_w = 18.0 + 8.0 + 10.0 + rate_w + if cw > 0.0 { 16.0 + cw } else { 0.0 } + 12.0;
    let compact = Rect::new(HUD_MARGIN, HUD_MARGIN + drop, compact_w, HUD_COMPACT_H);
    let expanded = Rect::new(
        HUD_MARGIN,
        HUD_MARGIN + drop,
        HUD_EXPANDED_W,
        HUD_EXPANDED_H,
    );
    (compact, expanded)
}

fn hud_footprint(p: &mut Painter, v: &View) -> Option<Rect> {
    if v.hud_vis <= VISIBLE {
        return None;
    }
    let (compact, expanded) = hud_frames(p, v);
    Some(lerp_rect(compact, expanded, v.hud_morph.clamp(0.0, 1.0)))
}

fn hud(p: &mut Painter, v: &View) {
    let vis = v.hud_vis;
    let morph = v.hud_morph.clamp(0.0, 1.0);
    let c = chips(&v.status);
    let rate = rate_line(&v.stats);
    let (compact, expanded) = hud_frames(p, v);
    let r = lerp_rect(compact, expanded, morph);
    let radius = lerp(HUD_COMPACT_H * 0.5, vd::RADIUS_L, morph);
    p.set_opacity(vis);
    p.glass(r, vd::GLASS_TINT_FULL, [radius; 4], vd::SHEEN_MAX);
    sheen_line(
        p,
        Rect::new(r.x + radius, r.y, (r.w - radius * 2.0).max(0.0), 1.0),
        0.35,
    );
    p.push_clip(r);
    let compact_alpha = (1.0 - morph * 2.5).clamp(0.0, 1.0) * vis;
    if compact_alpha > VISIBLE {
        p.set_opacity(compact_alpha);
        let cy = compact.y + HUD_COMPACT_H * 0.5;
        let x = compact.x + 18.0;
        p.rect(
            Rect::new(x, cy - 4.0, 8.0, 8.0),
            health_color(v.stats.fps),
            vd::RADIUS_PILL,
        );
        let rate_w = p.text(
            rate.as_str(),
            x + 18.0,
            cy + 6.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            true,
        );
        draw_chips(p, &c, x + 18.0 + rate_w + 16.0, cy - 12.0);
    }
    let expanded_alpha = ((morph - 0.35) / 0.65).clamp(0.0, 1.0) * vis;
    if expanded_alpha > VISIBLE {
        p.set_opacity(expanded_alpha);
        expanded_hud(
            p,
            v,
            Rect::new(r.x, r.y, HUD_EXPANDED_W, HUD_EXPANDED_H),
            &c,
        );
    }
    p.pop_clip();
    p.set_opacity(1.0);
}

fn frame_time(ms: Option<f32>) -> Line<16> {
    match ms {
        Some(ms) => Line::format(format_args!("{ms:.1} ms")),
        None => Line::format(format_args!("-")),
    }
}

fn expanded_hud(p: &mut Painter, v: &View, r: Rect, c: &Chips) {
    let x = r.x + 20.0;
    let inner = r.w - 40.0;
    let s = &v.stats;
    let fps: Line<16> = if s.samples == 0 {
        Line::format(format_args!("--"))
    } else {
        Line::format(format_args!("{:.0}", s.fps))
    };
    let fw = p.text(
        fps.as_str(),
        x,
        r.y + 44.0,
        ty::TITLE_L,
        vd::TEXT_PRIMARY,
        true,
    );
    p.text(
        tr("FPS"),
        x + fw + 6.0,
        r.y + 44.0,
        ty::OVERLINE,
        vd::TEXT_SECONDARY,
        false,
    );
    let ms: Line<16> = Line::format(format_args!("{:.1} ms", s.frame_ms));
    p.text_right(
        ms.as_str(),
        x + inner,
        r.y + 44.0,
        ty::LABEL,
        vd::TEXT_SECONDARY,
        true,
    );
    draw_chips(p, c, x, r.y + 58.0);

    let g = Rect::new(x, r.y + 94.0, inner, 96.0);
    sparkline(p, v, g);

    let low = if s.low1_fps > 0.0 {
        Line::format(format_args!("{:.0} fps", s.low1_fps))
    } else {
        Line::format(format_args!("-"))
    };
    let cols = [
        ("GPU", frame_time(s.gpu_ms)),
        ("CPU", frame_time((s.cpu_ms > 0.0).then_some(s.cpu_ms))),
        (tr("1% LOW"), low),
    ];
    let col_w = inner / 3.0;
    for (i, (label, text)) in cols.iter().enumerate() {
        let cx = x + col_w * i as f32;
        p.text(
            label,
            cx,
            r.y + 216.0,
            ty::OVERLINE,
            vd::TEXT_SECONDARY,
            false,
        );
        p.text(
            text.as_str(),
            cx,
            r.y + 240.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            true,
        );
    }

    let st = &v.status;
    let vy = r.y + 272.0;
    p.text("VRAM", x, vy, ty::OVERLINE, vd::TEXT_SECONDARY, false);
    let vram: Line<32> = Line::format(format_args!(
        "{:.1} / {:.1} GB",
        st.vram_used_gb, st.vram_total_gb
    ));
    p.text_right(
        vram.as_str(),
        x + inner,
        vy,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        true,
    );
    let frac = st.vram_fraction();
    let bar = Rect::new(x, vy + 9.0, inner, 6.0);
    p.rect(bar, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    let fill = if frac > VRAM_CORAL {
        vd::ACCENT_CORAL
    } else if frac > VRAM_AMBER {
        vd::STATUS_WARNING
    } else {
        vd::STATUS_INFO
    };
    p.rect(
        Rect::new(bar.x, bar.y, bar.w * frac, bar.h),
        fill,
        vd::RADIUS_PILL,
    );

    let (line, warn) = fg_line(st, s);
    let fy = r.y + 318.0;
    let dot = if warn {
        vd::STATUS_WARNING
    } else if st.fg == FgHealth::Off {
        vd::TEXT_TERTIARY
    } else {
        vd::STATUS_SUCCESS
    };
    p.rect(Rect::new(x, fy - 9.0, 8.0, 8.0), dot, vd::RADIUS_PILL);
    let color = if warn {
        vd::STATUS_WARNING
    } else {
        vd::TEXT_SECONDARY
    };
    p.text(line.as_str(), x + 16.0, fy, ty::CAPTION, color, false);
}

pub fn fg_line(st: &PerfStatus, s: &PerfStats) -> (Line<96>, bool) {
    let name = if st.fg_name.is_empty() {
        "FG"
    } else {
        st.fg_name
    };
    let mut cap: Line<32> = Line::new();
    if st.reflex_cap_fps > 0 {
        let _ = write_tf(&mut cap, " · Reflex {0} fps cap", &[&st.reflex_cap_fps]);
    }
    let smooth = s.jitter_ms < 1.0;
    let mut line: Line<96> = Line::new();
    match st.fg {
        FgHealth::Off => {
            let _ = write_tf(&mut line, "Frame generation off{0}", &[&cap.as_str()]);
            (line, false)
        }
        FgHealth::Active => {
            let pacing = tr(if smooth { "Smooth" } else { "Uneven pacing" });
            let _ = write_tf(
                &mut line,
                "{0} {1}×{2} · {3}",
                &[&name, &st.fg_factor, &cap.as_str(), &pacing],
            );
            (line, !smooth)
        }
        FgHealth::Paused => {
            let _ = write_tf(
                &mut line,
                "{0} {1}× paused{2}",
                &[&name, &st.fg_factor, &cap.as_str()],
            );
            (line, true)
        }
        FgHealth::Fallback => {
            let _ = write_tf(&mut line, "{0} fell back to 1×{1}", &[&name, &cap.as_str()]);
            (line, true)
        }
    }
}

fn spark_range(frame_ms: f32) -> f32 {
    if frame_ms > 20.0 {
        SPARK_MS_RANGE.max((frame_ms * 1.4).ceil())
    } else {
        SPARK_MS_RANGE
    }
}

fn sparkline(p: &mut Painter, v: &View, g: Rect) {
    p.rect(g, faded(vd::SURFACE_VOID, 0.55), vd::RADIUS_S);
    let plot = g.inset(8.0, 8.0);
    let range = spark_range(v.stats.frame_ms);
    let to_y = |ms: f32| plot.bottom() - (ms.clamp(0.0, range) / range) * plot.h;
    for (ms, label) in [(16.6f32, "16.6"), (8.3, "8.3")] {
        let y = to_y(ms);
        p.rect(
            Rect::new(plot.x + 34.0, y, plot.w - 34.0, 1.0),
            faded(vd::BORDER_CONTROL, 0.55),
            0.0,
        );
        p.text(
            label,
            plot.x,
            y + 5.0,
            ty::OVERLINE,
            vd::TEXT_SECONDARY,
            true,
        );
    }
    let n = v.spark_n.min(SPARK_FRAMES);
    if n < 2 {
        return;
    }
    let data = &v.spark[..n];
    let spike_ms = (v.stats.frame_ms * 1.35).max(16.6);
    let x0 = plot.x + 38.0;
    let step = (plot.right() - x0) / (SPARK_FRAMES - 1) as f32;
    let start = SPARK_FRAMES - n;
    let at = |i: usize| [x0 + (start + i) as f32 * step, to_y(data[i])];
    for i in 0..n - 1 {
        let spike = data[i].max(data[i + 1]) > spike_ms;
        let color = if spike {
            vd::ACCENT_CORAL
        } else {
            vd::ACCENT_CYAN
        };
        p.segment(at(i), at(i + 1), if spike { 2.5 } else { 2.0 }, color);
    }
    for (i, &ms) in data.iter().enumerate() {
        if ms > spike_ms {
            let [px, py] = at(i);
            p.rect(
                Rect::new(px - 4.0, py - 4.0, 8.0, 8.0),
                vd::ACCENT_CORAL,
                vd::RADIUS_PILL,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct ToastLane {
    center: f32,
    avoid: Option<Rect>,
}

const TOAST_TOP: f32 = 36.0;
const TOAST_H: f32 = 44.0;
const TOAST_GAP: f32 = 12.0;
const TOAST_RISE: f32 = 24.0;

fn toast_rect(lane: ToastLane, w: f32, level: f32, motion: f32) -> Rect {
    let x = lane.center - w * 0.5;
    let hidden = 1.0 - level.clamp(0.0, 1.0);
    let y = match lane.avoid {
        Some(h) if x < h.right() && x + w > h.x => {
            TOAST_TOP.max(h.bottom() + TOAST_GAP) + hidden * TOAST_RISE * motion
        }
        _ => TOAST_TOP - hidden * (TOAST_TOP + 60.0) * motion,
    };
    Rect::new(x, y, w, TOAST_H)
}

fn toast_shell(p: &mut Painter, r: Rect, level: f32) {
    p.set_opacity(level.clamp(0.0, 1.0));
    p.glass(r, vd::GLASS_TINT_FULL, [r.h * 0.5; 4], vd::SHEEN_MAX);
    sheen_line(p, Rect::new(r.x + r.h * 0.5, r.y, r.w - r.h, 1.0), 0.40);
}

fn segments_width(p: &mut Painter, segments: &[(&str, Tone)], token: TypeToken) -> f32 {
    segments
        .iter()
        .map(|(s, _)| p.measure(s, token, false))
        .sum()
}

fn hint_toast(p: &mut Painter, v: &View, lane: ToastLane) {
    let segments = hint_segments(&v.settings);
    let tw = segments_width(p, &segments, ty::LABEL);
    let r = toast_rect(lane, tw + 64.0, v.hint, v.motion());
    toast_shell(p, r, v.hint);
    p.gradient(
        Rect::new(r.x + 22.0, r.y + 18.0, 8.0, 8.0),
        vd::SUNSET_STOPS,
        vd::SUNSET_ANGLE_DEG,
        vd::RADIUS_PILL,
    );
    let mut x = r.x + 42.0;
    for (s, tone) in segments {
        x += p.text(s, x, r.y + 28.0, ty::LABEL, tone.color(), false);
    }
    p.set_opacity(1.0);
}

fn notice_toast(p: &mut Painter, v: &View, lane: ToastLane) {
    let mut msg: Line<96> = Line::new();
    match (v.notice_kind, v.fixed.get(0), v.fixed.len()) {
        (ToastKind::Undone, _, _) => {
            let _ = write_tf(&mut msg, "Auto-Fix undone", &[]);
        }
        (ToastKind::BundleCapturing, _, _) => {
            let _ = write_tf(&mut msg, "Capturing bug bundle...", &[]);
        }
        (ToastKind::Bundle(n), _, _) if n.is_saved() && n.in_default_folder() => {
            let _ = write_tf(&mut msg, "Saved {0}/{1}", &[&bundle::FOLDER, &n.name()]);
        }
        (ToastKind::Bundle(n), _, _) if n.is_saved() => {
            let _ = write_tf(&mut msg, "Saved {0}", &[&n.name()]);
        }
        (ToastKind::Bundle(_), _, _) => {
            let _ = write_tf(&mut msg, "Couldn't save the bug bundle", &[]);
        }
        (ToastKind::ApplyFailed(id), _, _) => {
            let _ = write_tf(
                &mut msg,
                "Couldn't change {0}, kept {1}",
                &[&id.spec().display_label(), &v.settings.display_label(id)],
            );
        }
        (ToastKind::SaveFailed(id), _, _) => {
            let _ = write_tf(
                &mut msg,
                "{0} changed but couldn't be saved",
                &[&id.spec().display_label()],
            );
        }
        (_, Some((id, _, new)), 1) => {
            let _ = write_tf(
                &mut msg,
                "Auto-Fix: {0} turned {1}",
                &[
                    &id.spec().display_label(),
                    &id.spec().display_option(new as usize),
                ],
            );
        }
        (_, _, n) => {
            let _ = write_tf(&mut msg, "Auto-Fix changed {0} settings", &[&n]);
        }
    }
    let mw = p.measure(msg.as_str(), ty::LABEL, false);
    let undo = v.undo_live && v.notice_kind == ToastKind::AutoFixed;
    let gw = glyph_width(p, v.device, Cue::Fix);
    let undo_label = tr("Undo");
    let uw = p.measure(undo_label, ty::LABEL, false);
    let tail = if undo { 24.0 + gw + 8.0 + uw } else { 0.0 };
    let r = toast_rect(lane, 42.0 + mw + tail + 22.0, v.notice, v.motion());
    toast_shell(p, r, v.notice);
    let cy = r.y + r.h * 0.5;
    if matches!(
        v.notice_kind,
        ToastKind::Undone | ToastKind::BundleCapturing
    ) {
        p.restart_icon(r.x + 26.0, cy, 7.0, vd::TEXT_SECONDARY);
    } else if matches!(
        v.notice_kind,
        ToastKind::ApplyFailed(_) | ToastKind::SaveFailed(_)
    ) || matches!(v.notice_kind, ToastKind::Bundle(n) if !n.is_saved())
    {
        octagon(p, r.x + 17.0, cy, 16.0);
    } else {
        p.check(r.x + 18.0, cy - 7.0, 14.0, vd::ACCENT_CYAN);
    }
    p.text(
        msg.as_str(),
        r.x + 42.0,
        cy + 6.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    if undo {
        let ux = r.x + 42.0 + mw + 24.0;
        p.rect(
            Rect::new(ux - 12.0, cy - 12.0, 1.0, 24.0),
            vd::BORDER_STRONG,
            0.0,
        );
        glyph(p, v.device, Cue::Fix, ux, cy);
        p.text(
            undo_label,
            ux + gw + 8.0,
            cy + 6.0,
            ty::LABEL,
            vd::ACCENT_CYAN,
            false,
        );
        p.hit(
            node::UNDO,
            Part::Button,
            Rect::new(ux - 8.0, r.y, gw + uw + 24.0, r.h),
        );
    }
    p.set_opacity(1.0);
}

fn pause_badge(p: &mut Painter, v: &View) {
    let (fw, fh) = (p.full_w(), p.full_h());
    let badge = tr(BADGE_LABEL);
    let lw = p.measure(badge, ty::LABEL, false);
    let keys = menu_keys(&v.settings);
    let kw = caps_width(p, keys);
    let w = 22.0 + lw + 12.0 + kw + 14.0;
    let rise = (1.0 - v.badge) * 12.0 * v.motion();
    let r = Rect::new(fw - HUD_MARGIN - w, fh - HUD_MARGIN - 44.0 + rise, w, 44.0);
    toast_shell(p, r, v.badge);
    let cy = r.y + r.h * 0.5;
    p.text(
        badge,
        r.x + 22.0,
        cy + 6.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    p.keycap(keys, r.x + 22.0 + lw + 12.0, cy, vd::TEXT_PRIMARY);
    p.set_opacity(1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::FgHealth;

    #[test]
    fn expanded_hud_displays_unknown_and_measured_gpu_times() {
        assert_eq!(frame_time(None).as_str(), "-");
        assert_eq!(frame_time(Some(7.5)).as_str(), "7.5 ms");
    }

    #[test]
    fn sparkline_keeps_headroom_with_or_without_frame_generation() {
        for ms in [43.7, 43.7 / 3.0] {
            assert!(spark_range(ms) > ms + 2.0);
        }
    }

    #[test]
    fn the_hint_and_banner_copy_is_exact() {
        let chord = Settings::defaults().with(SettingId::PadChord, crate::settings::value::ON);
        assert_eq!(
            hint_text(&chord).as_str(),
            "Graphics: F10 / Start+Select  ·  Perf HUD: F9"
        );
        assert_eq!(
            hint_text(&Settings::defaults()).as_str(),
            "Graphics: F10  ·  Perf HUD: F9"
        );
        assert_eq!(menu_keys(&chord), "F10 / Start+Select");
        assert_eq!(menu_keys(&Settings::defaults()), "F10");
        let (head, tail) = restart_banner_lines(2);
        assert_eq!(
            format!("{} — {tail}", head.as_str()),
            "2 settings need a game restart to apply — Keep playing or Restart later"
        );
        assert_eq!(
            restart_banner_lines(1).0.as_str(),
            "1 setting needs a game restart to apply"
        );
    }

    #[test]
    fn the_fg_health_line_reads_naturally_and_warns_on_trouble() {
        let st = PerfStatus {
            fg: FgHealth::Active,
            fg_factor: 2,
            fg_name: "Skodar",
            reflex_cap_fps: 118,
            ..PerfStatus::default()
        };
        let smooth = PerfStats {
            jitter_ms: 0.4,
            ..PerfStats::default()
        };
        let (l, warn) = fg_line(&st, &smooth);
        assert_eq!(l.as_str(), "Skodar 2× · Reflex 118 fps cap · Smooth");
        assert!(!warn);
        for fg in [FgHealth::Paused, FgHealth::Fallback] {
            assert!(fg_line(&PerfStatus { fg, ..st }, &smooth).1);
        }
        for (fg_name, label) in [
            ("DLSS", "DLSS"),
            ("XeSS", "XeSS"),
            ("Skodar", "Skodar"),
            ("", "FG"),
        ] {
            for fg in [FgHealth::Active, FgHealth::Paused, FgHealth::Fallback] {
                let status = PerfStatus { fg_name, fg, ..st };
                assert_eq!(chips(&status).fg.as_str(), format!("{label} 2×"));
                assert!(fg_line(&status, &smooth).0.as_str().starts_with(label));
            }
        }
        let rough = PerfStats {
            jitter_ms: 3.0,
            ..smooth
        };
        assert!(fg_line(&st, &rough).1);
    }

    fn linear(c: u8) -> f64 {
        let c = f64::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(c: Rgba) -> f64 {
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    fn over(top: Rgba, under: Rgba) -> Rgba {
        let a = f32::from(top.a) / 255.0;
        let mix = |t: u8, u: u8| (f32::from(t) * a + f32::from(u) * (1.0 - a)).round() as u8;
        Rgba {
            r: mix(top.r, under.r),
            g: mix(top.g, under.g),
            b: mix(top.b, under.b),
            a: 255,
        }
    }

    #[test]
    fn the_box_is_obsidian_glass_at_088_and_its_text_reads_over_a_white_scene() {
        assert_eq!(OBSIDIAN.a, (0.88f32 * 255.0).round() as u8);
        let worst = over(OBSIDIAN, WHITE);
        let card = over(faded(vd::SURFACE_BASE, 0.85), worst);
        for bg in [worst, card] {
            for fg in [
                vd::TEXT_PRIMARY,
                vd::TEXT_SECONDARY,
                vd::TEXT_TERTIARY,
                vd::ACCENT_CYAN,
                vd::ACCENT_CORAL,
                vd::STATUS_SUCCESS,
            ] {
                let (a, b) = (luminance(fg), luminance(bg));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(ratio >= 4.5, "{fg:?} on {bg:?}: {ratio:.2}");
            }
        }
    }

    fn to_linear(c: Rgba) -> [f64; 3] {
        [linear(c.r), linear(c.g), linear(c.b)]
    }

    fn blend_linear(top: Rgba, under: [f64; 3]) -> [f64; 3] {
        let a = f64::from(top.a) / 255.0;
        let t = to_linear(top);
        [0, 1, 2].map(|i| t[i] * a + under[i] * (1.0 - a))
    }

    fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
        let l = |c: [f64; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let (a, b) = (l(a), l(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn the_frame_rate_pill_reads_at_4_5_to_1_once_composited_in_linear_light() {
        let glass = blend_linear(OBSIDIAN, to_linear(vd::GLASS_WORST_CASE));
        let scenes = [[0.0; 3], to_linear(vd::GLASS_WORST_CASE), glass];
        for delta in [12.0, -12.0] {
            let (_, ink) = delta_label(delta).expect("label");
            for scene in scenes {
                let plate = blend_linear(faded(vd::SURFACE_VOID, PILL_PLATE), scene);
                let pill = blend_linear(faded(ink, PILL_TINT), plate);
                let ratio = contrast(to_linear(ink), pill);
                assert!(ratio >= 4.5, "{ink:?} over {scene:?}: {ratio:.2}");
            }
            let old = blend_linear(faded(ink, 0.16), to_linear(vd::GLASS_WORST_CASE));
            assert!(contrast(to_linear(ink), old) < 4.5);
        }
    }

    #[test]
    fn the_box_takes_about_a_third_of_the_screen_and_never_leaves_it() {
        assert_eq!(box_width(1920.0), 576.0);
        assert_eq!(box_width(3840.0), SHEET_MAX_W);
        assert_eq!(box_width(1280.0), SHEET_MIN_W);
        assert_eq!(box_width(500.0), 500.0 - 2.0 * BOX_MARGIN);
    }

    #[test]
    fn the_frame_rate_delta_reads_plus_or_minus_in_mint_or_coral() {
        let (gain, mint) = delta_label(8.2).expect("gain");
        assert_eq!((gain.as_str(), mint), ("+8 FPS", vd::STATUS_SUCCESS));
        let (loss, coral) = delta_label(-4.6).expect("loss");
        assert_eq!((loss.as_str(), coral), ("-5 FPS", vd::ACCENT_CORAL));
        assert!(delta_label(0.4).is_none());
        assert!(delta_label(-0.4).is_none());
    }

    #[test]
    fn every_blurb_is_plain_and_fits_its_card_in_the_narrowest_box() {
        use crate::settings::SettingId;
        use larp_ui::primitives::{FramePacket, OutputSpec};
        use larp_ui::text::TextSystem;
        let mut packet = FramePacket::with_capacity();
        let mut text = TextSystem::new();
        packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut p = Painter::new(&mut packet, &mut text);
        let inner = SHEET_MIN_W - 2.0 * PAD + 24.0 - 32.0;
        let mut wide = Vec::new();
        for id in SettingId::ALL {
            let spec = id.spec();
            for line in spec.blurb {
                assert!(!line.is_empty(), "{id:?}");
                assert!(!line.contains("LARP_"), "{id:?}: {line}");
                let w = p.measure(line, ty::CAPTION, false);
                if w > inner {
                    wide.push(format!("{id:?}: {line} ({w:.0})"));
                }
            }
        }
        assert!(wide.is_empty(), "wider than the card's {inner}: {wide:#?}");
    }

    #[test]
    fn both_footer_buttons_fit_their_half_of_the_narrowest_box() {
        use larp_ui::primitives::{FramePacket, OutputSpec};
        use larp_ui::text::TextSystem;
        let mut packet = FramePacket::with_capacity();
        let mut text = TextSystem::new();
        packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut p = Painter::new(&mut packet, &mut text);
        let half = (SHEET_MIN_W - 2.0 * PAD + 24.0 - GAP) * 0.5;
        for label in [FULL_MENU_LABEL, bundle::BUTTON_LABEL] {
            let w = p.measure(label, FOOTER_TYPE, false);
            assert!(
                w + 24.0 <= half,
                "{label} is {w:.0} wide in a {half:.0} button"
            );
        }
        assert!(bundle::BUTTON_LABEL.contains(bundle::HOTKEY));
    }

    #[test]
    fn the_rows_scroll_only_as_far_as_the_focused_row_needs() {
        assert_eq!(row_scroll(9.0 * ROW_H, 10, 10.0 * ROW_H), 0.0);
        let view = 4.0 * ROW_H;
        assert_eq!(row_scroll(0.0, 10, view), 0.0);
        assert_eq!(row_scroll(3.0 * ROW_H, 10, view), 0.0);
        for i in 0..10 {
            let focus_y = i as f32 * ROW_H;
            let s = row_scroll(focus_y, 10, view);
            let top = focus_y - s;
            assert!(
                top >= 0.0 && top + ROW_H - 6.0 <= view,
                "row {i}: scroll {s}"
            );
            assert!(s <= 10.0 * ROW_H - 6.0 - view);
        }
        assert_eq!(row_scroll(9.0 * ROW_H, 10, view), 10.0 * ROW_H - 6.0 - view);
    }

    #[test]
    fn every_device_has_a_glyph_for_every_cue() {
        for d in [Device::Xbox, Device::PlayStation, Device::Keyboard] {
            let faces: Vec<_> = CUES.iter().map(|&c| glyph_for(d, c)).collect();
            for (i, a) in faces.iter().enumerate() {
                for b in &faces[i + 1..] {
                    assert_ne!(a, b, "{d:?}");
                }
            }
        }
    }
}
