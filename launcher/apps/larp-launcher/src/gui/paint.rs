use super::*;
use image::{
    DynamicImage,
    imageops::{self, FilterType},
};
use larp_ui::i18n::{tf, tr};
const WHITE: Rgba = Rgba::hex(0xfffaff);
const SUB: Rgba = Rgba::hex(0xc9c6dc);
const CYAN: Rgba = Rgba::hex(0x67f4ed);
const PINK: Rgba = Rgba::hex(0xff94b8);
const BASE: Rgba = Rgba::hex(0x100e20);
const PANEL: Rgba = Rgba::hex(0x201c33);
const LINE: Rgba = Rgba::hex(0x4a415f);
const DARK: Rgba = Rgba::hex(0x14090c);
const GRAD: [Rgba; 3] = [
    Rgba::hex(0xffc573),
    Rgba::hex(0xff9184),
    Rgba::hex(0xff75b6),
];
const XESS_NOTICE: &str = "XeSS files are missing. With XeSS enabled, start the game once from launcher.cmd to download them.";
const DEV_HINT: &str =
    "Developer Mode is off. Turn it on to let the game pause background shader work.";
const DEV_BUTTON: &str = "Open Developer Mode";
const MOTION_WIDTH: f32 = 390.;
const WHY_TOP: f32 = 449.;
const HELP_Y: f32 = 270.;
const NOTICE_GAP: f32 = 29.;
const MEMORY_AUTO: &str = "Automatic memory optimization with zero performance impact.";
const MEMORY_LOW: &str = "Saves extra RAM (~0.5-1 GB) for 16 GB PCs by trimming prewarm and streaming caches; may add slight pop-in or load hitches.";
const PREWARM_FULL_OVER_LOW: &str = "Shader prewarm Full overrides this.";
const PREWARM_ESSENTIAL_OVER_AUTO: &str = "Shader prewarm Essential overrides this.";
const ENV_PREWARM_OVER: &str = "env.ini LARP_PREWARM_TIER overrides this.";
impl Field<'_> {
    fn blurb(&self) -> &'static str {
        match self.key {
            "overlay_style" => {
                "Quick side panel keeps the live game clear; Classic opens the full multi-tab menu."
            }
            "frame_generator" => "Chooses which technology draws extra frames for smoother motion.",
            "frame_generation" => {
                "Adds extra frames for smoother motion. Higher settings can delay input."
            }
            "streamline" => "Lets NVIDIA handle extra frames. Turn it off when using Skodar.",
            "vsync" => "Prevents horizontal tears in motion. It can delay input.",
            "reflex" => "Reduces input delay. Boost can use more power.",
            "upscaler" => "Renders a smaller picture and scales it up to improve frame rate.",
            "upscaler_mode" => {
                "Quality looks sharper. Performance draws fewer pixels for more speed."
            }
            "rr_mode" => {
                "Controls Ray Reconstruction detail. Balanced avoids shimmer and flicker on most GPUs."
            }
            "frame_warp" => "Adjusts the view just before it appears so aiming feels quicker.",
            "sync_interval" => {
                "Sets how many screen refreshes each frame lasts. Higher values lower your frame rate."
            }
            "no_tearing" => "Stops the screen showing parts of two frames at once.",
            "dlss_preset" => {
                "Chooses how NVIDIA sharpens the picture. Try another if edges shimmer."
            }
            "rt_ultra" => {
                "Tunes how reflections and lighting are cleaned up. Default (stock) keeps ray tracing on."
            }
            "aniso_16" => "Keeps roads and surfaces sharp at an angle. May cost a little speed.",
            "weather_fix" => "Corrects how weather effects appear in the game.",
            "resolution" => {
                "Sets the picture size. More pixels look sharper but can lower frame rate."
            }
            "display_mode" => "Play in a window, fill the screen, or hide the window borders.",
            "monitor" => "Chooses which screen shows the game.",
            "launcher_pacing" => "Controls how the runtime spaces frames to keep motion smooth.",
            "frame_rate" => "Limits frames per second. A lower cap can reduce heat and power use.",
            "hdr" => "Shows brighter highlights and more color on compatible screens.",
            "hdr_paper_white" => "Adjusts how bright menus and on-screen details look with HDR on.",
            key if key == FIELDS[21].key => "Shows button hints for your controller or keyboard.",
            "ds_haptics" => "Lets you feel in-game effects through a DualSense controller.",
            "mfg_unlocker" => {
                "Enables extra frames on RTX 20, 30 and 40 cards. Restart the game to apply."
            }
            "launcher_prewarm_tier" => {
                "Full prepares shaders for smoother gameplay. Essential starts faster."
            }
            "launcher_heatwave" => "Turn off to remove the shimmering haze above hot surfaces.",
            "low_memory" => MEMORY_AUTO,
            "pipeline_hold" => "Keeps graphics work ready to reuse. Drawn saves memory.",
            "ui_half" => "Half uses less video memory but can make text and menus softer.",
            "xess_fg" => "XeSS replaces NVIDIA or AMD frame generation. 3× and 4× need Intel Arc.",
            _ => niche::details(self.key).1,
        }
    }
}
fn memory_help(low: bool, prewarm: Option<&str>, ini: Option<&str>) -> String {
    let mut help = String::from(tr(if low { MEMORY_LOW } else { MEMORY_AUTO }));
    let mode_tier = if low { "essential" } else { "full" };
    let note = match (ini, low, prewarm) {
        (Some(tier), _, _) if tier.eq_ignore_ascii_case(mode_tier) => None,
        (Some(_), _, _) => Some(ENV_PREWARM_OVER),
        (None, true, Some("full")) => Some(PREWARM_FULL_OVER_LOW),
        (None, false, Some("essential")) => Some(PREWARM_ESSENTIAL_OVER_AUTO),
        _ => None,
    };
    if let Some(note) = note {
        help.push(' ');
        help.push_str(tr(note));
    }
    help
}
impl AppState {
    fn memory_blurb(&self) -> String {
        memory_help(
            self.low_ram(),
            self.options
                .get("launcher_prewarm_tier")
                .map(|v| v.to_ascii_lowercase())
                .as_deref(),
            self.env.get("LARP_PREWARM_TIER").map(String::as_str),
        )
    }
}
fn display_value(key: &str, raw: &str) -> String {
    match (key, raw) {
        ("low_memory", "off") => "Auto",
        ("low_memory", "on") => "Low RAM",
        ("overlay_style", "quick") => "Quick side panel",
        ("overlay_style", "classic") => "Classic full menu",
        ("nv_vsync", "0x60925292") => "Use game setting",
        ("nv_vsync", "0x08416747") => "Force off",
        ("nv_vsync", "0x47814940") => "Force on",
        ("nv_vsync", "0x18888888") => "Fast Sync",
        ("nv_power", "0x0") => "Adaptive",
        ("nv_power", "0x1") => "Max performance",
        ("nv_power", "0x5") => "Optimal power",
        ("nv_shader_cache", "0x2800") => "10 GB",
        ("nv_shader_cache", "0x19000") => "100 GB",
        ("nv_shader_cache", "0xffffffff") => "Unlimited",
        (_, v) if v.starts_with("0x") => return v.into(),
        ("resolution", "monitor") => "Match monitor",
        ("xess_fg", "2" | "3" | "4") => return format!("XeSS {raw}×"),
        ("rt_ultra", "off") => "Default (stock)",
        ("rt_ultra", "rr") => "DLSS RR",
        ("launcher_pacing", "auto") => "Auto VRR",
        ("launcher_pacing", "fixed") => "Fixed 60 fps",
        ("launcher_pacing", "manual") => "Manual cap",
        ("dlss_preset", "j") => "Preset J",
        ("dlss_preset", "k") => "Preset K",
        ("dlss_preset", "l") => "Preset L",
        ("dlss_preset", "m") => "Preset M",
        (_, "dlss") => "DLSS",
        (_, "dlss-rr") => "DLSS RR",
        (_, "rr") => "Ray Reconstruction",
        (_, "fsr") => "FSR",
        (_, "mvfg") => "MVFG",
        (_, "dittosr") => "DittoSR",
        (_, "xess") => "XeSS",
        (_, "playstation") => "PlayStation",
        (_, "xbox") => "Xbox",
        (_, "keys") => "Keyboard",
        (_, "default" | "") => "Default",
        ("ui_half", "on") => "Half",
        (_, "on") => "On",
        (_, "off") => "Off",
        (_, "boost") => "Boost",
        (_, "quality") => "Quality",
        (_, "balanced") => "Balanced",
        (_, "performance") => "Performance",
        (_, "native") => "Native",
        (_, "ultra_performance" | "ultra performance") => "Ultra Performance",
        (_, v) if v.starts_with(|c: char| c.is_ascii_digit()) => return v.replace('x', "×"),
        (_, v) => {
            return v
                .split(['_', ' '])
                .map(|word| {
                    let mut ch = word.chars();
                    ch.next()
                        .map(|first| format!("{}{}", first.to_uppercase(), ch.as_str()))
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    .into()
}
fn preset_subtitle(preset: &legacy::Quality) -> String {
    let game = &preset.game;
    let rate = match game["frame_rate"].as_str() {
        "unlimited" => tr("Uncapped").to_string(),
        fps => format!("{fps} fps"),
    };
    let res: &str = if preset.launcher["resolution"] == "monitor" {
        tr("Match monitor")
    } else {
        &game["resolution"]
    };
    format!("{res} · {rate}")
}
fn ty(size: f32) -> TypeToken {
    let size = size.max(16.5);
    TypeToken {
        size,
        line: size * 1.43,
        semibold: true,
    }
}
fn label(p: &mut Painter, s: &str, x: f32, y: f32, size: f32, c: Rgba) {
    p.text(s, x, y, ty(size), c, false);
}
fn fit(p: &mut Painter, s: &str, w: f32, size: f32) -> String {
    let mut t = tr(s).chars().take(150).collect::<String>();
    if p.measure(&t, ty(size), false) > w {
        while p.measure(&t, ty(size), false) > w - 22. && !t.is_empty() {
            t.pop();
        }
        t.push('…')
    }
    t
}
fn boxy(p: &mut Painter, r: Rect, c: Rgba) {
    p.rect(r, c, 16.);
    p.border(r, LINE, 1., 16., None);
}
fn png(dir: &Path, name: &str) -> Option<DynamicImage> {
    let data = core::read(&dir.join(name), 32 << 20).ok()?;
    let mut r =
        image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Png);
    let mut lim = image::Limits::default();
    lim.max_image_width = Some(5120);
    lim.max_image_height = Some(4096);
    lim.max_alloc = Some(96 << 20);
    r.limits(lim);
    r.decode().ok()
}
impl AppState {
    fn background(&mut self, w: u32, h: u32, s: f32, x: f32, y: f32) {
        let home = self.page == Page::Home;
        if (self.backdrop.width, self.backdrop.height) == (w, h) {
            if self.home_bg != home
                && let Some(other) = &mut self.alternate
            {
                std::mem::swap(&mut self.backdrop, other);
                self.home_bg = home;
            }
            return;
        }
        self.alternate = None;
        self.home_bg = home;
        let (logo, hero) = self.sources.get_or_insert_with(|| {
            (
                png(&self.art, "logo.png"),
                png(&self.art, "launcher_hero.png"),
            )
        });
        let (logo, hero) = (logo.as_ref(), hero.as_ref());
        self.custom_art = hero.is_some() && logo.is_some();
        let mut img = if let Some(hero) = hero {
            let mut out = image::RgbaImage::from_pixel(w, h, image::Rgba([16, 14, 32, 255]));

            let height = (w as f32 * 9. / 16.).round() as u32;
            let resized = hero.resize_exact(w, height.max(1), FilterType::Triangle);
            imageops::overlay(&mut out, &resized, 0, 0);
            out
        } else {
            let dusk = larp_ui::backdrop::dusk(w, h);
            image::RgbaImage::from_raw(w, h, dusk.rgba).unwrap()
        };
        let mut setup = self.custom_art.then(|| img.clone());
        if self.custom_art {
            // Keep faces below the Home navigation, but fill Setup to the top.
            let shift = (((y + 80.) * s) as u32).min(h) as usize * w as usize * 4;
            let bytes = img.as_mut();
            let end = bytes.len() - shift;
            bytes.copy_within(0..end, shift);
            for p in bytes[..shift].as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[16, 14, 32, 255]);
            }
        }
        for (u, v, p) in img.enumerate_pixels_mut() {
            let a = ((u as f32 / s - x - 70.) / 530.).clamp(0., 1.);
            let b = ((v as f32 / s - y - 310.) / 237.).clamp(0., 1.);
            let f = (0.22 + 0.78 * a) * (1. - b * b * (3. - 2. * b));
            for (c, k) in p.0[..3].iter_mut().zip([16., 14., 32.]) {
                *c = (k + (*c as f32 - k) * f) as u8
            }
            p.0[3] = 255;
        }
        if self.custom_art {
            let mut plain = setup.take().unwrap();
            // Darken the text column independently of the Home logo.
            for (u, v, p) in plain.enumerate_pixels_mut() {
                let a = ((u as f32 / s - x - 440.) / 380.).clamp(0., 1.);
                let b = ((v as f32 / s - y - 310.) / 237.).clamp(0., 1.);
                let f = (0.09 + 0.91 * a) * (1. - b * b * (3. - 2. * b));
                for (c, k) in p.0[..3].iter_mut().zip([16., 14., 32.]) {
                    *c = (k + (*c as f32 - k) * f) as u8;
                }
            }
            let mark = logo.unwrap().resize_exact(
                (410. * s) as u32,
                (231. * s) as u32,
                FilterType::Triangle,
            );
            imageops::overlay(
                &mut img,
                &mark,
                ((x - 6.) * s) as i64,
                ((y + 120.) * s) as i64,
            );
            let mut other = plain;
            if !home {
                std::mem::swap(&mut img, &mut other)
            }
            self.alternate = Some(Image {
                width: w,
                height: h,
                rgba: other.into_raw(),
            });
        }
        self.backdrop = Image {
            width: w,
            height: h,
            rgba: img.into_raw(),
        };
        self.bg_revision += 1;
    }
    fn spring(&mut self, id: u32, start: f32, target: f32, token: SpringToken) -> f32 {
        let now = self.now();
        let sp = self
            .springs
            .entry(id)
            .or_insert_with(|| Spring::at_rest(start as f64, token, now));
        if self.reduce || self.os_reduce || self.smoke {
            *sp = Spring::at_rest(target as f64, token, now)
        }
        if sp.target != target as f64 {
            sp.retarget(target as f64, now)
        }
        self.animate |= !sp.is_settled(now);
        sp.sample(now, None) as f32
    }
    fn mark(&mut self, p: &mut Painter, id: u32, r: Rect) {
        if self.highlighted(id) {
            if self.mode == InputMode::Pointer {
                p.border(r, WHITE.alpha(0.48), 1.5, 12., None);
                return;
            }
            let a = [r.x, r.y, r.w, r.h];
            let [x, y, w, h] = std::array::from_fn(|i| {
                self.spring(
                    920 + i as u32,
                    a[i],
                    a[i],
                    SpringToken {
                        k: 5200.,
                        ..SPRING_FOCUS
                    },
                )
            });
            p.border(
                Rect::new(x, y, w, h).inset(-3., -3.),
                CYAN,
                2.,
                14.,
                Some((CYAN.alpha(0.22), 6.)),
            );
        }
    }
    fn button(&mut self, p: &mut Painter, id: u32, r: Rect, s: &str, active: bool) {
        let hot = id == PLAY || id == NEXT || id == FIX;
        if hot {
            p.gradient(r, GRAD, 12., 13.)
        } else {
            p.rect(
                r,
                if active {
                    CYAN
                } else if self.highlighted(id) {
                    Rgba::hex(0x36314c)
                } else {
                    PANEL
                },
                12.,
            );
            if !active {
                p.border(r, LINE, 1., 12., None)
            }
        }
        let size = if id == PLAY { 25. } else { 16. };
        let t = fit(p, s, r.w - 16., size);
        let text_center = r.x + r.w * 0.5 + if id == PLAY { 12. } else { 0. };
        p.text_center(
            &t,
            text_center,
            r.y + r.h * 0.5 + size * 0.35,
            ty(size),
            if hot || active { DARK } else { WHITE },
        );
        if id == PLAY {
            let tw = p.measure(&t, ty(size), false);
            p.shape(
                Rect::new(
                    text_center - tw * 0.5 - 27.,
                    r.y + r.h * 0.5 - 10.,
                    17.,
                    20.,
                ),
                Shape::TriangleRight,
                DARK,
            );
        }
        if id != 0 {
            p.hit(id, Part::Button, r);
            self.mark(p, id, r)
        }
    }
    fn toggle(&mut self, p: &mut Painter, id: u32, x: f32, y: f32, on: bool) {
        let t = if on { 24. } else { 0. };
        let dx = self.spring(1000 + id, t, t, SPRING_TOGGLE);
        p.rect(Rect::new(x, y, 54., 30.), if on { CYAN } else { LINE }, 15.);
        p.rect(
            Rect::new(x + 4. + dx, y + 4., 22., 22.),
            if on { BASE } else { WHITE },
            11.,
        )
    }
    fn cards(&mut self, p: &mut Painter, x: f32, y: f32) {
        for (i, name) in NAMES.iter().enumerate() {
            let r = Rect::new(x + i as f32 * 240., y, 226., 110.);
            let selected = self.selected == Some(i);
            p.rect(r, if selected { Rgba::hex(0x14353e) } else { PANEL }, 16.);
            p.border(
                r,
                if selected { CYAN } else { LINE },
                if selected { 2. } else { 1. },
                16.,
                None,
            );
            label(
                p,
                if i == 3 {
                    "RECOMMENDED"
                } else {
                    ["PERFORMANCE", "BALANCED", "DETAIL", "", "MAX QUALITY"][i]
                },
                r.x + 17.,
                y + 26.,
                12.,
                if selected || i == 3 { CYAN } else { SUB },
            );
            if selected {
                p.rect(Rect::new(r.right() - 28., y + 15., 11., 11.), CYAN, 6.);
            }
            label(p, name, r.x + 17., y + 59., 20., WHITE);
            let subtitle = preset_subtitle(&self.legacy.quality[*name]);
            let mut token = ty(16.5);
            while token.size > 12. && p.measure(&subtitle, token, false) > r.w - 26. {
                token.size -= 0.5;
            }
            p.text(&subtitle, r.x + 17., y + 88., token, SUB, false);
            if self.presets() {
                p.hit(PRESET + i as u32, Part::Button, r);
                self.mark(p, PRESET + i as u32, r);
            }
        }
    }
    pub fn paint(&mut self, spec: OutputSpec) -> Result<()> {
        let (w, h) = (spec.width, spec.height);
        let s = (w as f32 / 1280.).min(h as f32 / 800.);
        let (x, y) = ((w as f32 / s - 1280.) / 2., (h as f32 / s - 800.) / 2.);
        self.background(w, h, s, x, y);
        self.seq += 1;
        self.animate = false;
        let mut packet = std::mem::take(&mut self.packet);
        let mut text = self.text.take().unwrap();
        text.set_scale(s);
        packet.reset(spec, self.seq);
        let mut p = Painter::new(&mut packet, &mut text);
        p.s = s;
        p.begin_slot(SLOT_MIDDLE);
        if self.page != Page::Home {
            p.rect(
                Rect::new(0., 0., w as f32 / s, h as f32 / s),
                BASE.with_alpha(if matches!(self.page, Page::Setup(_)) {
                    155
                } else {
                    251
                }),
                0.,
            );
        }
        let slide = self.spring(900, 19., 0., SPRING_PAGE);
        if let Page::Setup(n) = self.page {
            self.setup(&mut p, x + slide, y, n)
        } else {
            p.rect(
                Rect::new(0., 0., w as f32 / s, y + 80.),
                BASE.with_alpha(249),
                0.,
            );
            p.gradient(Rect::new(x + 47., y + 25., 34., 30.), GRAD, 45., 8.);
            label(&mut p, "CL", x + 53., y + 47., 18., DARK);
            label(&mut p, "LAUNCHER", x + 92., y + 48., 22., WHITE);
            for (i, t) in TABS.iter().enumerate() {
                let rect = Rect::new(
                    x + [284., 422., 577., 762., 973.][i],
                    y + 18.,
                    [124., 141., 171., 197., 176.][i],
                    44.,
                );
                self.button(
                    &mut p,
                    NAV + i as u32,
                    rect,
                    t,
                    self.page == PAGES[i]
                        || (self.page == Page::Niche && self.niche_from.0 == PAGES[i])
                        || i == 4 && matches!(self.page, Page::History | Page::Overrides),
                )
            }
            if !self.presets() {
                let width = if self.save_error.is_some() {
                    465.
                } else {
                    1210.
                };
                let banner = fit(
                    &mut p,
                    self.banner
                        .as_deref()
                        .unwrap_or("Signed build · Legacy presets unavailable"),
                    width - 30.,
                    17.,
                );
                p.rect(Rect::new(x + 35., y + 82., width, 28.), BASE, 6.);
                p.text_center(&banner, x + 35. + width * 0.5, y + 102., ty(16.), PINK);
            }
            match self.page {
                Page::Home => self.home(&mut p, x + slide, y),
                Page::Graphics | Page::Niche | Page::Display | Page::Controls => {
                    self.fields(&mut p, x + slide, y)
                }
                _ => self.tools(&mut p, x + slide, y),
            }
        }
        if let Some(error) = self.save_error {
            let top = if matches!(self.page, Page::Setup(_)) {
                24.
            } else {
                81.
            };
            let inset = if top == 81. && !self.presets() {
                475.
            } else {
                0.
            };
            let width = 1210. - inset;
            let error = fit(&mut p, error, width - 24., 17.);
            p.rect(
                Rect::new(x + 35. + inset, y + top, width, 30.),
                Rgba::hex(0x482239),
                6.,
            );
            p.text_center(&error, x + 640. + inset * 0.5, y + top + 21., ty(17.), PINK);
        }
        if self.now() >= self.flash {
            self.flash = 0.;
        }
        if self.now() >= self.until {
            self.until = 0.;
        }
        if self.until > 0. || self.task.is_some() {
            let off = self.spring(901, 45., 0., SPRING_TOAST);
            let left = if self.page == Page::Tools && self.cleanup.label(false).is_some() {
                649.
            } else {
                350.
            };
            let r = Rect::new(x + left, y + 732. + off, 580., 54.);
            boxy(&mut p, r, Rgba::hex(0x193846));
            let msg = if let Some(t) = &self.task {
                let n = t.progress.load(Ordering::Relaxed);
                if n == 0 {
                    format!("{}…", tr(t.label))
                } else if n < 6 {
                    format!("{} · {n} / 6", tr(t.label))
                } else {
                    tr("Preparing artwork…").into()
                }
            } else {
                self.message.clone()
            };
            let undo = self.undo.is_some() && self.task.is_none();
            let t = fit(&mut p, &msg, if undo { 435. } else { 540. }, 16.);
            label(&mut p, &t, r.x + 17., r.y + 33., 16., WHITE);
            if undo {
                self.button(
                    &mut p,
                    UNDO,
                    Rect::new(r.right() - 108., r.y + 8., 98., 38.),
                    "Undo",
                    true,
                )
            }
        }
        let err = p.error();
        packet.finish();
        packet.require_atlas(text.atlas());
        self.packet = packet;
        self.text = Some(text);
        ensure!(err.is_none(), "Paint failed {err:?}");
        self.packet
            .validate(spec)
            .map_err(|e| anyhow::anyhow!("Packet {e:?}"))?;
        Ok(())
    }
    fn home(&mut self, p: &mut Painter, x: f32, y: f32) {
        if !self.custom_art {
            label(p, "GDK Runtime", x + 48., y + 210., 53., WHITE);
            label(p, "Launcher", x + 48., y + 274., 57., PINK);
        }
        self.button(
            p,
            PLAY,
            Rect::new(x + 48., y + 382., 304., 72.),
            "PLAY",
            false,
        );
        if self.writable()
            && let Some(label) = self.cleanup.label(true)
        {
            let width = if self.cleanup.armed() { 500. } else { 300. };
            self.button(
                p,
                if self.cleanup.armed() {
                    CONFIRM_CLEAN
                } else {
                    CLEAN
                },
                Rect::new(x + 375., y + 397., width, 42.),
                &label,
                self.cleanup.armed(),
            );
        }
        label(p, "Quality preset", x + 48., y + 531., 25., WHITE);
        let summary = if !self.presets() {
            "Presets unavailable on this build"
        } else if self.selected.is_some() {
            "Changes save automatically"
        } else {
            "Current settings  ·  Choose a preset to apply it"
        };
        p.text_right(summary, x + 1232., y + 530., ty(15.), SUB, false);
        self.cards(p, x + 48., y + 551.);
        let mut chips = vec![
            (
                GAME,
                if self.game.is_some() {
                    tf("Target ready  ·  {0}", &[&self.version])
                } else {
                    "Select target executable".into()
                },
            ),
            (SHADERS, "Shaders auto-managed".into()),
            (
                STEAM,
                if self.installed {
                    "In Steam  ✓"
                } else {
                    "Add to Steam"
                }
                .into(),
            ),
        ];
        let n = self.guard.edits.len() + self.guard.blocked.len();
        if n > 0 {
            chips.push((NAV + 1, tf("{0} need attention", &[&n.to_string()])))
        }
        if self.offer() {
            chips.push((HEAP, "NVIDIA shader heap".into()))
        }
        for (i, (id, t)) in chips.iter().enumerate() {
            if self.writable() || (*id == GAME && self.game.is_none()) {
                self.button(
                    p,
                    *id,
                    Rect::new(
                        x + 48. + [0., 395., 625., 797., 991.][i],
                        y + 682.,
                        [383., 218., 160., 182., 193.][i],
                        43.,
                    ),
                    t,
                    false,
                )
            }
        }
    }
    fn consent(&mut self, p: &mut Painter, r: Rect) {
        boxy(p, r, PANEL);
        label(p, "Close Steam for me", r.x + 16., r.y + 29., 17., WHITE);
        self.toggle(p, CONSENT, r.right() - 72., r.y + 8., self.close_steam);
        p.hit(CONSENT, Part::Toggle, r);
        self.mark(p, CONSENT, r);
    }
    fn offer(&self) -> bool {
        self.heap
            .as_ref()
            .is_some_and(|r| r.state == nv_heap::State::Offer)
    }
    fn setup(&mut self, p: &mut Painter, x: f32, y: f32, n: u8) {
        let left = x + 96.;
        label(
            p,
            "XBOX SERIES COMPATIBILITY RUNTIME",
            left,
            y + 113.,
            17.,
            PINK,
        );
        for i in 0..3 {
            p.rect(
                Rect::new(left + i as f32 * 83., y + 145., 73., 5.),
                if i < n { CYAN } else { LINE },
                3.,
            )
        }
        label(
            p,
            [
                "Select target executable",
                "Choose your quality",
                "Finish setup",
            ][n as usize - 1],
            left,
            y + 227.,
            46.,
            WHITE,
        );
        p.rect(
            Rect::new(x + 1038., y + 85., 152., 40.),
            BASE.with_alpha(235),
            12.,
        );
        label(
            p,
            &tf("STEP  0{0}  /  03", &[&n.to_string()]),
            x + 1055.,
            y + 113.,
            15.,
            SUB,
        );
        match n {
            1 => {
                label(
                    p,
                    "Select the GDK title executable to launch",
                    left,
                    y + 271.,
                    19.,
                    SUB,
                );
                boxy(p, Rect::new(left, y + 319., 1088., 104.), PANEL);
                label(p, "TARGET EXECUTABLE", left + 24., y + 355., 13., CYAN);
                let path = self
                    .game
                    .as_ref()
                    .map(|v| v.display().to_string())
                    .unwrap_or_else(|| "No executable selected".into());
                let t = fit(p, &path, 805., 19.);
                label(p, &t, left + 24., y + 393., 19., WHITE);
                self.button(
                    p,
                    BROWSE,
                    Rect::new(left + 858., y + 345., 203., 52.),
                    "Browse…",
                    false,
                );
                for (i, (k, v)) in self.hardware().iter().enumerate() {
                    let x = left
                        + if i == 0 {
                            0.
                        } else if i == 1 {
                            534.
                        } else {
                            765.
                        };
                    label(p, k, x, y + 501., 14., SUB);
                    let t = fit(
                        p,
                        v,
                        if i == 0 {
                            504.
                        } else if i == 1 {
                            190.
                        } else {
                            325.
                        },
                        20.,
                    );
                    label(p, &t, x, y + 539., 20., WHITE);
                }
            }
            2 => {
                label(
                    p,
                    "You can switch presets from Home at any time.",
                    left,
                    y + 276.,
                    19.,
                    SUB,
                );
                self.cards(p, x + 48., y + 367.);
            }
            _ => {
                for (i, (id, t, on)) in [(
                    STEAM,
                    "Add a direct-launch shortcut to Steam",
                    self.first_steam,
                )]
                .iter()
                .enumerate()
                {
                    let r = Rect::new(left, y + 299. + i as f32 * 100., 1088., 84.);
                    boxy(p, r, PANEL);
                    label(p, t, left + 25., r.y + 50., 20., WHITE);
                    self.toggle(p, *id, r.right() - 85., r.y + 27., *on);
                    p.hit(*id, Part::Toggle, r);
                    self.mark(p, *id, r)
                }
                if self.first_steam {
                    self.consent(p, Rect::new(left + 355., y + 502., 410., 46.));
                }
                if self.steam.len() > 1 {
                    self.button(
                        p,
                        ACCOUNT,
                        Rect::new(left, y + 502., 310., 44.),
                        &tf(
                            "Steam account  ·  {0}",
                            &[&self.steam[self.account].1.to_string()],
                        ),
                        false,
                    )
                }
                self.button(
                    p,
                    DONE,
                    Rect::new(x + 728., y + 616., 178., 64.),
                    "Go to Home",
                    false,
                )
            }
        }
        self.button(
            p,
            BACK,
            Rect::new(left, y + 616., 155., 64.),
            if n == 1 && !self.persisted {
                "Quit"
            } else if n == 1 {
                "Home"
            } else {
                "Back"
            },
            false,
        );
        self.button(
            p,
            if n == 3 { PLAY } else { NEXT },
            Rect::new(x + 928., y + 616., 256., 64.),
            if n == 3 { "PLAY" } else { "Continue" },
            false,
        );
    }
    fn hardware(&self) -> [(&'static str, String); 3] {
        let hw = &self.hw;
        [
            (
                "GRAPHICS",
                hw.gpu.clone().unwrap_or("System adapter".into()),
            ),
            (
                "VIDEO MEMORY",
                hw.dedicated_mib
                    .map(|n| format!("{:.1} GB", n as f64 / 1024.))
                    .unwrap_or("Unknown".into()),
            ),
            (
                "DISPLAY",
                hw.resolution
                    .clone()
                    .zip(hw.refresh)
                    .map(|(r, h)| format!("{r}  ·  {h} Hz"))
                    .unwrap_or("No active display".into()),
            ),
        ]
    }
    pub(super) fn needs_xess(&self) -> bool {
        !self.xess_ready && !self.value(FIELDS[XESS]).eq_ignore_ascii_case("off")
    }
    fn fields(&mut self, p: &mut Painter, x: f32, y: f32) {
        let graphics = self.page == Page::Graphics;
        let niche_page = self.page == Page::Niche;
        let display = self.page == Page::Display;
        let left = x + 48.;
        let side = x + 844.;
        label(
            p,
            if niche_page {
                "Niche Options"
            } else if graphics {
                "Graphics"
            } else if display {
                "Display & HDR"
            } else {
                "Controls"
            },
            left,
            y + 153.,
            37.,
            WHITE,
        );
        if graphics {
            self.button(
                p,
                SIMPLE,
                Rect::new(x + 286., y + 116., 110., 46.),
                "Simple",
                !self.advanced,
            );
            self.button(
                p,
                ADV,
                Rect::new(x + 406., y + 116., 130., 46.),
                "Advanced",
                self.advanced,
            );
            if let Some(notice) = self.guard.notice {
                p.wrap(notice, side, y + 119., 385., ty(16.5), PINK);
            }
        }
        if graphics || niche_page {
            let q = self
                .search
                .as_ref()
                .map(|s| tf("Find   {0}|", &[s]))
                .unwrap_or_else(|| "Search    Ctrl + F".into());
            let width = if niche_page { 470. } else { 255. };
            self.button(
                p,
                FIND,
                Rect::new(x + 557., y + 116., width, 46.),
                &q,
                false,
            )
        }
        let rows = self.rows();
        if niche_page {
            self.button(
                p,
                BACK,
                Rect::new(x + 1100., y + 116., 130., 46.),
                "Back",
                false,
            );
            let count = if rows.is_empty() {
                "0 results".into()
            } else {
                tf(
                    "{0}–{1} of {2}",
                    &[
                        &(self.offset + 1).to_string(),
                        &(self.offset + 7).min(rows.len()).to_string(),
                        &rows.len().to_string(),
                    ],
                )
            };
            label(p, &count, x + 355., y + 146., 17., SUB);
        }
        let n = self.guard.edits.len() + self.guard.blocked.len();
        if rows.is_empty() {
            label(p, "No matching settings", left, y + 260., 22., SUB);
        }
        let simple = graphics && !self.advanced && self.search.is_none();
        let (limit, stride, height) = if simple { (8, 65., 58.) } else { (7, 74., 64.) };
        for (line, &i) in rows.iter().skip(self.offset).take(limit).enumerate() {
            let f = self.row(i);
            let id = ROW + i as u32;
            let r = Rect::new(left, y + 198. + line as f32 * stride, 764., height);
            let cy = r.y + height / 2.;
            let err = self.guard.edits.contains_key(f.key);
            let flash = self.flash > self.now() && self.changed.iter().any(|s| s == f.key);
            p.rect(
                r,
                if flash {
                    Rgba::hex(0x185456)
                } else if err {
                    Rgba::hex(0x482239)
                } else if self.highlighted(id) {
                    Rgba::hex(0x29354b)
                } else {
                    PANEL
                },
                12.,
            );
            if self.different(f) {
                p.rect(Rect::new(left + 12., cy - 4., 8., 8.), CYAN, 4.)
            }
            let title = fit(p, f.title, if err { 275. } else { 405. }, 19.);
            label(p, &title, left + 33., cy + 7., 19., WHITE);
            let current = self.value(f).to_owned();
            if err {
                p.shape(
                    Rect::new(left + 317., cy - 12., 24., 24.),
                    Shape::Octagon,
                    Rgba::hex(0xff6582),
                );
                label(p, "!", left + 326., cy + 6., 16., DARK);
                label(p, "Conflict", left + 351., cy + 6., 16., PINK)
            }
            let enabled = self.editable(f);
            if i == 20 {
                let track = Rect::new(left + 324., cy - 20., 282., 40.);
                let pos =
                    track.w * ((current.parse::<f32>().unwrap_or(150.) - 80.) / 420.).clamp(0., 1.);
                p.rect(Rect::new(track.x, cy - 3., track.w, 6.), LINE, 3.);
                p.rect(Rect::new(track.x, cy - 3., pos.max(1.), 6.), CYAN, 3.);
                p.rect(Rect::new(track.x + pos - 9., cy - 9., 18., 18.), WHITE, 9.);
                p.text_right(
                    &tf("{0} nits", &[&current]),
                    r.right() - 23.,
                    cy + 6.,
                    ty(18.),
                    WHITE,
                    false,
                );
                if enabled {
                    p.hit(id, Part::Label, Rect::new(left, r.y, 320., height));
                    p.hit(id, Part::SliderTrack, track)
                }
            } else if !niche_page
                && !matches!(
                    f.key,
                    "launcher_prewarm_tier" | "pipeline_hold" | "overlay_style"
                )
                && f.choices.split('|').count() == 2
            {
                let text = display_value(f.key, &current);
                if enabled {
                    self.toggle(p, id, r.right() - 82., cy - 15., current != "off");
                    p.hit(id, Part::Label, Rect::new(left, r.y, 660., height));
                    p.hit(
                        id,
                        Part::Toggle,
                        Rect::new(r.right() - 98., r.y, 98., height),
                    );
                }
                p.text_right(&text, r.right() - 104., cy + 6., ty(17.), SUB, false);
            } else {
                let value = display_value(f.key, &current);
                let v = if let Some((_, input)) =
                    self.list_edit.as_ref().filter(|(index, _)| *index == i)
                {
                    let mut tail = input.as_str();
                    while p.measure(tail, ty(17.), false) > 202. {
                        tail = &tail[1..];
                    }
                    format!("{tail}|")
                } else if i == 18
                    && let Some(custom) = &self.custom
                {
                    tf("Custom  {0}|", &[custom])
                } else {
                    fit(p, &value, 212., 17.)
                };
                p.text_center(&v, left + 608., cy + 6., ty(17.), WHITE);
                if enabled {
                    for (xx, shape) in [
                        (left + 469., Shape::TriangleLeft),
                        (left + 736., Shape::TriangleRight),
                    ] {
                        p.shape(Rect::new(xx, cy - 7., 10., 14.), shape, CYAN)
                    }
                    p.hit(id, Part::Label, Rect::new(left, r.y, 450., height));
                    p.hit(id, Part::StepLeft, Rect::new(left + 450., r.y, 48., height));
                    p.hit(
                        id,
                        if i == 18 && self.custom.is_some() {
                            Part::Value
                        } else {
                            Part::StepRight
                        },
                        Rect::new(left + 498., r.y, 219., height),
                    );
                    p.hit(
                        id,
                        Part::StepRight,
                        Rect::new(left + 717., r.y, 47., height),
                    );
                }
            }
            if !enabled {
                p.hit(id, Part::Label, r);
            }
            self.mark(p, id, r);
        }
        boxy(p, Rect::new(side, y + 198., 388., 508.), PANEL);
        let a = side + 24.;
        let focused = rows
            .iter()
            .skip(self.offset)
            .take(limit)
            .find(|&&i| self.highlighted(ROW + i as u32))
            .map(|&i| self.row(i));
        if let Some(f) = focused {
            let value = display_value(f.key, self.value(f));
            let title = fit(p, &tf("{0} · {1}", &[tr(f.title), tr(&value)]), 338., 18.);
            label(p, &title, a, y + 237., 18., CYAN);
            let blurb = if f.key == "low_memory" {
                self.memory_blurb()
            } else {
                f.blurb().into()
            };
            let bottom = p.wrap(&blurb, a, y + HELP_Y, 340., ty(16.5), WHITE);
            if f.key == "xess_fg" && self.needs_xess() {
                p.wrap(XESS_NOTICE, a, bottom + NOTICE_GAP, 340., ty(16.5), PINK);
            }
        } else {
            label(
                p,
                if niche_page {
                    "Niche Options"
                } else if graphics {
                    "Graphics"
                } else if display {
                    "Display details"
                } else {
                    "Controls"
                },
                a,
                y + 243.,
                24.,
                WHITE,
            );
            p.wrap(
                "Point to a setting or select it to see what it does.",
                a,
                y + 282.,
                335.,
                ty(17.),
                SUB,
            );
        }
        if graphics {
            if n > 0 {
                label(p, "Review settings", a, y + 477., 22., PINK);
                self.button(
                    p,
                    WHY,
                    Rect::new(a + 238., y + WHY_TOP, 100., 40.),
                    "Why?",
                    false,
                );
                if self.why {
                    let msg = if self.guard.edits.contains_key("streamline") {
                        "Skodar needs Streamline off to avoid generating frames twice."
                    } else if !self.guard.blocked.is_empty() {
                        "Check launch overrides and missing requirements in Help & Tools."
                    } else {
                        "Frame generation and screen sync need compatible settings."
                    };
                    p.wrap(msg, a, y + 512., 340., ty(16.5), SUB);
                }
                if !self.guard.edits.is_empty() && self.writable() {
                    let fixes = self
                        .guard
                        .edits
                        .iter()
                        .map(|(k, v)| {
                            let title = FIELDS
                                .iter()
                                .find(|f| f.key == k)
                                .map_or("Setting", |f| f.title);
                            tf("{0} → {1}", &[tr(title), tr(&display_value(k, v))])
                        })
                        .collect::<Vec<_>>()
                        .join("  ·  ");
                    let summary = fit(p, &fixes, 340., 16.5);
                    label(p, &summary, a, y + 582., 16.5, WHITE);
                    self.button(p, FIX, Rect::new(a, y + 601., 340., 46.), "Auto-Fix", false);
                } else {
                    self.button(
                        p,
                        ENV,
                        Rect::new(a, y + 601., 340., 46.),
                        "View overrides",
                        false,
                    );
                }
            } else {
                label(p, "No conflicts found", a, y + 481., 23., WHITE);
                label(p, "CURRENT PRESET", a, y + 532., 14., CYAN);
                label(
                    p,
                    self.selected.map_or("Custom", |i| NAMES[i]),
                    a,
                    y + 565.,
                    23.,
                    WHITE,
                );
                if self.selected.is_some() {
                    label(p, "•   Different from preset", a, y + 618., 16., CYAN);
                }
            }
            let count = (7..14)
                .chain(MFG..RR)
                .chain([XESS])
                .filter(|&i| self.different(FIELDS[i]))
                .count();
            if self.advanced && self.presets() {
                self.button(
                    p,
                    NICHE,
                    Rect::new(a, y + 655., 340., 43.),
                    "Niche Options",
                    false,
                );
            } else if !self.advanced && count > 0 {
                self.button(
                    p,
                    45,
                    Rect::new(a, y + 655., 340., 43.),
                    &tf("{0} advanced changes active", &[&count.to_string()]),
                    false,
                );
            } else if n == 0 {
                label(p, "Changes save automatically", a, y + 663., 16., SUB);
            }
        } else if niche_page {
            if let Some(f) = focused {
                label(p, f.key, a, y + 410., 16., CYAN);
            }
            let hint = if self.list_edit.is_some()
                || focused.is_some_and(|f| !f.choices.contains('|'))
            {
                "Type IDs separated by commas. Enter saves, Esc cancels. Leave blank to reset."
            } else {
                "Changes save automatically. For custom values, edit options.ini and reopen the launcher."
            };
            p.wrap(hint, a, y + 444., 332., ty(16.5), SUB);
            self.button(
                p,
                OPTIONS_FILE,
                Rect::new(a, y + 552., 340., 52.),
                "Open options.ini",
                false,
            );
            self.button(
                p,
                ENV_FILE,
                Rect::new(a, y + 620., 340., 52.),
                "Open env.ini",
                false,
            );
        } else if display {
            label(p, &self.hardware()[2].1, a, y + 426., 23., WHITE);
            let cap = self
                .hw
                .refresh
                .and_then(|hz| launch::vrr_rate(hz, &self.settings));
            p.wrap(&cap.map(|fps| tf("Auto VRR targets {0} base fps. Use it only if the screen supports a variable refresh rate.", &[&fps.to_string()])).unwrap_or_else(||"Connect an active display to use Auto VRR.".into()),a,y+466.,333.,ty(17.),SUB);
            if self.custom.is_some() {
                p.wrap(
                    "Type fps, then Enter · On a controller use left/right (±5), then A.",
                    a,
                    y + 614.,
                    332.,
                    ty(17.),
                    WHITE,
                );
            }
        } else {
            label(p, "Settings", a, y + 411., 23., WHITE);
            label(p, "F10  /  Start + Select", a, y + 450., 18., SUB);
            p.wrap(
                "Nintendo button glyphs are unavailable in this version.",
                a,
                y + 619.,
                333.,
                ty(17.),
                SUB,
            );
        }
        if !simple {
            self.pager(p, left, y, rows.len());
        }
    }
    fn pager(&mut self, p: &mut Painter, x: f32, y: f32, n: usize) {
        if self.offset > 0 {
            self.button(
                p,
                PREV,
                Rect::new(x, y + 731., 119., 44.),
                "Previous",
                false,
            )
        }
        if self.offset + 7 < n {
            self.button(
                p,
                MORE,
                Rect::new(x + 130., y + 731., 119., 44.),
                "Next",
                false,
            )
        }
    }
    fn tools(&mut self, p: &mut Painter, x: f32, y: f32) {
        let l = x + 48.;
        let title = match self.page {
            Page::History => "Restore a snapshot",
            Page::Overrides => "Launch overrides",
            Page::Shader => "Shader management",
            _ => "Help & Tools",
        };
        label(p, title, l, y + 154., 37., WHITE);
        if self.page != Page::Tools {
            self.button(
                p,
                BACK,
                Rect::new(x + 1100., y + 116., 130., 46.),
                "Back",
                false,
            );
            if self.page == Page::Shader {
                p.wrap("The runtime translates shaders natively. The first start can take longer while it prepares shaders. To use custom DXIL files, enable Shader overrides in Niche Options.",l,y+254.,730.,ty(21.),SUB);
                return;
            }
            let history = self.page == Page::History;
            if !history {
                self.button(
                    p,
                    OPTIONS_FILE,
                    Rect::new(x + 610., y + 116., 221., 46.),
                    "Open options.ini",
                    false,
                );
                self.button(
                    p,
                    ENV_FILE,
                    Rect::new(x + 850., y + 116., 221., 46.),
                    "Open env.ini",
                    false,
                );
            }
            let list = if history {
                self.snapshots
                    .iter()
                    .map(|id| tf("Restore   ·   {0}", &[id]))
                    .collect::<Vec<_>>()
            } else {
                self.env
                    .iter()
                    .map(|(k, v)| format!("{k}   =   {v}"))
                    .collect()
            };
            if list.is_empty() {
                label(
                    p,
                    if history {
                        "No saved snapshots yet"
                    } else {
                        "No active overrides"
                    },
                    l,
                    y + 250.,
                    20.,
                    SUB,
                )
            }
            for (i, t) in list.iter().skip(self.offset).take(7).enumerate() {
                let r = Rect::new(l, y + 198. + i as f32 * 73., 1184., 61.);
                if history && self.writable() {
                    self.button(p, RESTORE + i as u32, r, t, false)
                } else {
                    let text = fit(p, t, 1150., 17.);
                    label(p, &text, l + 16., r.y + 36., 17., WHITE)
                }
            }
            self.pager(p, l, y, list.len());
            return;
        }
        if self.developer_hint() {
            p.wrap(DEV_HINT, x + 335., y + 116., 355., ty(16.), SUB);
            self.button(
                p,
                DEVELOPER,
                Rect::new(x + 703., y + 113., 215., 46.),
                DEV_BUTTON,
                false,
            );
        }
        if self.steam.len() > 1 {
            self.button(
                p,
                ACCOUNT,
                Rect::new(x + 936., y + 113., 296., 46.),
                &tf(
                    "Steam account · {0}",
                    &[&self.steam[self.account].1.to_string()],
                ),
                false,
            )
        }
        let heap = if self.probe.is_some() {
            "Checking NVIDIA profile…".into()
        } else {
            use nv_heap::State::*;
            self.heap
                .as_ref()
                .map(|r| match r.state {
                    Unknown => "NVIDIA driver profile not found".into(),
                    Offer => tf("Ready to apply · {0} MiB", &[&r.target.to_string()]),
                    Adequate | Verified => "Already configured".into(),
                    Requested => "Waiting for driver confirmation".into(),
                    Failed => "Update failed · Select to retry".into(),
                    Declined => "Skipped · Select to apply".into(),
                })
                .unwrap_or_else(|| self.heap_status.clone())
        };
        let heap_ok = self.offer()
            || self.heap.as_ref().is_some_and(|r| {
                matches!(r.state, nv_heap::State::Failed | nv_heap::State::Declined)
            });
        let items = [
            (
                STEAM,
                if self.installed {
                    "In Steam · Update shortcut"
                } else {
                    "Add to Steam"
                },
                "Launches the target executable directly from Steam",
                true,
            ),
            (
                DESKTOP,
                "Desktop shortcut",
                "Open Compatibility Launcher from your desktop",
                true,
            ),
            (
                REPORT,
                "Create problem report",
                "Save a private ZIP and show it in Explorer",
                true,
            ),
            (
                INCLUDE_SAVE,
                "Include latest save",
                "Attach save and settings to next report",
                true,
            ),
            (HEAP, "NVIDIA shader heap", &heap, heap_ok),
            (
                HISTORY,
                "Restore settings",
                "Browse automatic snapshots",
                true,
            ),
            (
                ENV,
                "Advanced overrides",
                "View active launch overrides",
                true,
            ),
        ];
        for (i, (id, title, sub, ok)) in items.iter().enumerate() {
            let r = Rect::new(
                l + (i % 2) as f32 * 601.,
                y + 188. + (i / 2) as f32 * 104.,
                583.,
                91.,
            );
            let enabled = *ok && (self.writable() || matches!(*id, REPORT | INCLUDE_SAVE | ENV));
            boxy(p, r, PANEL);
            label(
                p,
                title,
                r.x + 25.,
                r.y + 36.,
                22.,
                if enabled { WHITE } else { SUB },
            );
            let sub = fit(p, sub, 492., 17.);
            label(p, &sub, r.x + 25., r.y + 67., 17., SUB);
            if *id == INCLUDE_SAVE {
                self.toggle(p, *id, r.right() - 82., r.y + 30., self.include_save);
                p.hit(*id, Part::Toggle, r);
                self.mark(p, *id, r);
            } else if enabled {
                p.shape(
                    Rect::new(r.right() - 42., r.y + 38., 11., 15.),
                    Shape::TriangleRight,
                    CYAN,
                );
                p.hit(*id, Part::Button, r);
                self.mark(p, *id, r);
            }
        }
        if self.writable() {
            let width = if self.presets() {
                self.button(
                    p,
                    NICHE,
                    Rect::new(l + MOTION_WIDTH + 18., y + 610., 565. - MOTION_WIDTH, 74.),
                    "Niche Options",
                    false,
                );
                MOTION_WIDTH
            } else {
                583.
            };
            let r = Rect::new(l, y + 610., width, 74.);
            boxy(p, r, PANEL);
            label(
                p,
                if self.os_reduce {
                    "Reduce motion · Windows"
                } else {
                    "Reduce motion"
                },
                l + 25.,
                r.y + 45.,
                19.,
                WHITE,
            );
            self.toggle(
                p,
                MOTION,
                r.right() - 82.,
                r.y + 22.,
                self.reduce || self.os_reduce,
            );
            if !self.os_reduce {
                p.hit(MOTION, Part::Toggle, r);
                self.mark(p, MOTION, r)
            }
        }
        if self.writable() {
            self.consent(p, Rect::new(l + 601., y + 625., 334., 46.));
        }
        if self.writable()
            && let Some(label) = self.cleanup.label(false)
        {
            self.button(
                p,
                if self.cleanup.armed() {
                    CONFIRM_CLEAN
                } else {
                    CLEAN
                },
                Rect::new(l, y + 703., 583., 54.),
                &label,
                self.cleanup.armed(),
            );
        }
        if self.issue.is_some() {
            self.button(
                p,
                ISSUE,
                Rect::new(l + 950., y + 610., 234., 74.),
                "Open issue draft",
                false,
            )
        }
    }
}

#[test]
fn v06_mfg_labels() {
    for (mode, label) in [("auto", "Auto"), ("on", "On"), ("off", "Off")] {
        assert_eq!(display_value("mfg_unlocker", mode), label);
    }
}

#[test]
fn memory_mode_labels_and_help() -> Result<()> {
    let field = FIELDS.iter().find(|f| f.key == "low_memory").unwrap();
    assert_eq!(field.title, "Memory mode");
    assert_eq!(display_value("low_memory", "off"), "Auto");
    assert_eq!(display_value("low_memory", "on"), "Low RAM");
    assert_eq!(
        memory_help(false, None, None),
        "Automatic memory optimization with zero performance impact."
    );
    assert_eq!(
        memory_help(true, None, None),
        "Saves extra RAM (~0.5-1 GB) for 16 GB PCs by trimming prewarm and streaming caches; may add slight pop-in or load hitches."
    );
    assert_eq!(
        memory_help(true, Some("full"), None),
        format!("{MEMORY_LOW} {PREWARM_FULL_OVER_LOW}")
    );
    assert_eq!(
        memory_help(false, Some("essential"), None),
        format!("{MEMORY_AUTO} {PREWARM_ESSENTIAL_OVER_AUTO}")
    );
    assert_eq!(memory_help(true, Some("essential"), None), MEMORY_LOW);
    assert_eq!(memory_help(false, Some("full"), None), MEMORY_AUTO);
    assert_eq!(
        memory_help(true, Some("full"), Some("Essential")),
        MEMORY_LOW
    );
    assert_eq!(
        memory_help(false, Some("essential"), Some("full")),
        MEMORY_AUTO
    );
    for (low, ini) in [
        (true, "full"),
        (true, ""),
        (false, "essential"),
        (false, ""),
    ] {
        let mode = if low { MEMORY_LOW } else { MEMORY_AUTO };
        assert_eq!(
            memory_help(low, None, Some(ini)),
            format!("{mode} {ENV_PREWARM_OVER}")
        );
    }
    let d = tempfile::tempdir()?;
    let mut a = smoke::fixture(d.path(), None, d.path().join("art"))?;
    a.legacy = legacy::load_for(legacy::V06)?;
    let field = *field;
    for raw in ["off", "OFF", "", "maybe", " on"] {
        a.options.insert("low_memory".into(), raw.into());
        assert_eq!(a.value(field), "off", "{raw:?}");
        assert_eq!(display_value(field.key, a.value(field)), "Auto", "{raw:?}");
        assert_eq!(a.memory_blurb(), MEMORY_AUTO, "{raw:?}");
    }
    for raw in ["on", "ON", "On"] {
        a.options.insert("low_memory".into(), raw.into());
        assert_eq!(a.value(field), "on", "{raw:?}");
        assert_eq!(
            display_value(field.key, a.value(field)),
            "Low RAM",
            "{raw:?}"
        );
    }
    a.options
        .insert("launcher_prewarm_tier".into(), "Full".into());
    assert_eq!(
        a.memory_blurb(),
        format!("{MEMORY_LOW} {PREWARM_FULL_OVER_LOW}")
    );
    a.env.insert("LARP_PREWARM_TIER".into(), "essential".into());
    assert_eq!(a.memory_blurb(), MEMORY_LOW);
    a.env.insert("LARP_PREWARM_TIER".into(), String::new());
    assert_eq!(a.memory_blurb(), format!("{MEMORY_LOW} {ENV_PREWARM_OVER}"));
    a.env.clear();
    a.options.remove("launcher_prewarm_tier");
    assert_eq!(a.memory_blurb(), MEMORY_LOW);
    a.options.remove("low_memory");
    assert_eq!(a.memory_blurb(), MEMORY_AUTO);
    Ok(())
}

#[test]
fn v06_prewarm_labels() {
    assert_eq!(display_value("ui_half", "on"), "Half");
    assert_eq!(display_value("ui_half", "half"), "Half");
    assert_eq!(display_value("launcher_prewarm_tier", "full"), "Full");
    assert_eq!(
        display_value("launcher_prewarm_tier", "essential"),
        "Essential"
    );
}

#[test]
fn rt_denoiser_title_and_modes() {
    let field = FIELDS.iter().find(|f| f.key == "rt_ultra").unwrap();
    assert_eq!(field.title, "RT denoiser tuning");
    for (raw, label) in [
        ("off", "Default (stock)"),
        ("auto", "Auto"),
        ("crisp", "Crisp"),
        ("max", "Max"),
        ("raw", "Raw"),
        ("rr", "DLSS RR"),
    ] {
        assert_eq!(display_value(field.key, raw), label);
    }
}
#[test]
fn ordinary_toggles_still_show_off() {
    for key in ["streamline", "launcher_heatwave"] {
        assert_eq!(display_value(key, "off"), "Off");
    }
}
#[test]
fn home_subtitles_match_release_presets() -> Result<()> {
    let l = legacy::load()?;
    for name in NAMES {
        let game = &l.quality[name].game;
        let rate = if name == "Low-End PC" {
            "30 fps"
        } else {
            "Uncapped"
        };
        assert_eq!(
            preset_subtitle(&l.quality[name]),
            format!(
                "{} · {rate}",
                if name == "PS5 Pro" {
                    "Match monitor"
                } else {
                    &game["resolution"]
                }
            )
        );
    }
    Ok(())
}

#[test]
fn all_settings_have_plain_help() {
    for f in FIELDS {
        assert!(
            !f.blurb().trim().is_empty() && !f.blurb().contains("LARP_"),
            "{}",
            f.key
        );
    }
}

#[test]
fn rr_and_xess_labels() {
    assert!(FIELDS[RR].game && !FIELDS[XESS].game);
    assert_eq!(
        FIELDS[RR]
            .choices
            .split('|')
            .map(|v| display_value("rr_mode", v))
            .collect::<Vec<_>>(),
        [
            "Default",
            "Native",
            "Quality",
            "Balanced",
            "Performance",
            "Ultra Performance"
        ]
    );
    assert_eq!(
        FIELDS[XESS]
            .choices
            .split('|')
            .map(|v| display_value("xess_fg", v))
            .collect::<Vec<_>>(),
        ["Off", "XeSS 2×", "XeSS 3×", "XeSS 4×"]
    );
}

#[test]
fn ultrawide_sizes_and_monitor_pass_frontier() -> Result<()> {
    let l = legacy::load_for(legacy::V06)?;
    let pattern = regex::Regex::new(r"^(default|monitor|[1-9][0-9]{2,4}x[1-9][0-9]{2,4})$")?;
    let field = FIELDS.iter().find(|f| f.key == "resolution").unwrap();
    assert_eq!(
        field.choices,
        "default|monitor|1280x720|1920x1080|2560x1080|2560x1440|3440x1440|3840x1600|3840x2160|5120x1440|5120x2160"
    );
    for raw in field.choices.split('|') {
        assert!(pattern.is_match(raw));
        let opt = Map::from([("resolution".into(), raw.into())]);
        assert_eq!(frontier::validated(&l, &opt)?["resolution"], raw);
        assert_eq!(
            display_value("resolution", raw),
            match raw {
                "default" => "Default".into(),
                "monitor" => "Match monitor".into(),
                _ => raw.replace('x', "×"),
            }
        );
    }
    Ok(())
}

#[test]
fn help_and_conflict_layout_at_both_window_sizes() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = smoke::fixture(d.path(), None, d.path().join("art"))?;
    a.legacy = legacy::load_for(legacy::V06)?;
    a.reduce = true;
    a.developer_mode = Some(false);
    a.options.insert("xess_fg".into(), "4".into());
    a.guard.edits.insert("streamline".into(), "off".into());
    a.selected = Some(0);
    a.steam = vec![(d.path().into(), 1), (d.path().into(), 2)];
    for (w, h) in [(1280, 800), (1024, 680)] {
        let spec = OutputSpec::new(w, h, 1);
        let scale = (w as f32 / 1280.).min(h as f32 / 800.);
        let y = (h as f32 / scale - 800.) / 2.;
        a.goto(Page::Graphics);
        a.why = true;
        a.advanced = false;
        a.paint(spec)?;
        a.soft_publish();
        let hit = |id| a.hits.iter().find(|h| h.node == id).unwrap().rect;
        let why = hit(WHY);
        assert!(why.bottom() < hit(FIX).y);
        assert!(hit(FIX).bottom() < hit(45).y);
        assert!(hit(45).bottom() <= (y + 706.) * scale);
        a.goto(Page::Tools);
        a.paint(spec)?;
        a.soft_publish();
        let hit = |id| a.hits.iter().find(|h| h.node == id).unwrap().rect;
        assert!(!a.include_save);
        assert!(hit(STEAM).right() < hit(DESKTOP).x);
        assert!(hit(REPORT).right() < hit(INCLUDE_SAVE).x);
        assert!(hit(DESKTOP).bottom() < hit(INCLUDE_SAVE).y);
        for id in [DESKTOP, STEAM, REPORT, INCLUDE_SAVE, HISTORY, ENV] {
            let r = hit(id);
            for h in a.hits.iter().filter(|h| h.node != id) {
                let q = h.rect;
                assert!(
                    r.right() <= q.x || q.right() <= r.x || r.bottom() <= q.y || q.bottom() <= r.y,
                    "{id} overlaps {}",
                    h.node
                );
            }
        }
        let button = hit(DEVELOPER);
        assert!(button.right() < hit(ACCOUNT).x);
        assert!(button.bottom() < hit(STEAM).y);
        let mut packet = FramePacket::default();
        packet.reset(spec, 1);
        let mut p = Painter::new(&mut packet, a.text.as_mut().unwrap());
        p.s = scale;
        let help = ty(16.5);
        for row in niche::entries(&a.legacy.plan)? {
            let f = row.field();
            assert!(p.measure(f.title, ty(19.), false) <= 405., "{}", f.key);
            assert!(
                HELP_Y + p.wrapped_height(f.blurb(), 340., help) < 390.,
                "{}",
                f.key
            );
            assert!(p.measure(f.key, ty(16.), false) < 340.);
        }
        for (raw, text) in [
            ("quick", "Quick side panel"),
            ("classic", "Classic full menu"),
        ] {
            assert_eq!(display_value("overlay_style", raw), text);
            assert!(p.measure(text, ty(17.), false) < 212.);
        }
        assert!(p.measure("Attach save and settings to next report", ty(17.), false) < 460.);
        assert!(p.measure("Niche Options", ty(37.), false) + 48. < 355.);
        assert!(p.measure("Reduce motion · Windows", ty(19.), false) + 25. < MOTION_WIDTH - 82.);
        let longest = FIELDS
            .iter()
            .map(|f| p.wrapped_height(f.blurb(), 340., help))
            .fold(0_f32, f32::max);
        let memory = [
            (false, None, None),
            (false, Some("essential"), None),
            (false, None, Some("")),
            (true, None, None),
            (true, Some("full"), None),
            (true, None, Some("")),
        ]
        .into_iter()
        .map(|(low, prewarm, ini)| memory_help(low, prewarm, ini))
        .map(|blurb| p.wrapped_height(&blurb, 340., help))
        .fold(0_f32, f32::max);
        assert!((y + HELP_Y + memory - help.line) * scale < why.y);
        let sdk_bottom = y + HELP_Y + longest - help.line
            + NOTICE_GAP
            + p.wrapped_height(XESS_NOTICE, 340., help);
        assert!(sdk_bottom * scale < why.y);
        assert!(p.measure("Help & Tools", ty(37.), false) + 48. < 335.);
        assert!((335. + 355.) * scale < button.x);
        assert!((y + 116. + p.wrapped_height(DEV_HINT, 355., ty(16.))) * scale < hit(STEAM).y);
        assert!((p.measure(DEV_BUTTON, ty(16.), false) + 16.) * scale <= button.w);
    }
    Ok(())
}
