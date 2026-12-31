//! `Page::Servers`: AmericasM's public servers. The list is loaded when the page opens or on Refresh, never at start.

use super::{
    design::*,
    paint::{LIST_TOP, LIST_W, LIST_X, SIDE_W, SIDE_X, boxy, fit, label, tag, wrap_clamped},
    *,
};
use larp_launcher::servers::{self, ListError, Server};

const BOTTOM: f32 = 728.;
const ROW_H: f32 = 74.;
const ROW_STRIDE: f32 = 80.;
/// A list younger than this is shown again as it is.
const FRESH: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct Servers {
    list: Option<Result<Vec<Server>, ListError>>,
    pub(super) loaded: Option<Instant>,
    job: Option<std::thread::JoinHandle<Result<Vec<Server>, ListError>>>,
    selected: Option<String>,
    pub(super) installed: bool,
}

impl Servers {
    pub(super) fn all(&self) -> &[Server] {
        match &self.list {
            Some(Ok(list)) => list,
            _ => &[],
        }
    }

    pub(super) fn loading(&self) -> bool {
        self.job.is_some()
    }

    fn selected(&self) -> Option<&Server> {
        let id = self.selected.as_ref()?;
        self.all().iter().find(|s| s.id == *id)
    }
}

impl AppState {
    pub(super) fn open_servers(&mut self) {
        self.check_americasm();
        let fresh = self
            .servers
            .loaded
            .is_some_and(|loaded| loaded.elapsed() < FRESH);
        if !fresh {
            self.load_servers();
        }
    }

    pub(super) fn check_americasm(&mut self) {
        if !self.smoke {
            self.servers.installed = servers::americasm_installed();
        }
    }

    fn load_servers(&mut self) {
        if self.smoke || self.servers.loading() {
            return;
        }
        let http = self.http.clone();
        self.servers.list = None;
        self.servers.loaded = None;
        self.servers.job = std::thread::Builder::new()
            .spawn(move || servers::fetch(&*http))
            .ok();
        if self.servers.job.is_none() {
            self.show_servers(Err(ListError::Unreachable("No thread".into())));
        }
    }

    pub(super) fn poll_servers(&mut self) {
        if let Some(job) = self.servers.job.take_if(|job| job.is_finished()) {
            let list = job
                .join()
                .unwrap_or_else(|_| Err(ListError::Unreachable("The check stopped".into())));
            self.show_servers(list);
        }
    }

    pub(super) fn show_servers(&mut self, mut list: Result<Vec<Server>, ListError>) {
        match &mut list {
            Ok(list) => {
                self.servers.loaded = Some(Instant::now());
                for server in list {
                    self.keep_drawable(server);
                }
            }
            Err(e) => self.log(&format!("AmericasM server list: {e:?}")),
        }
        self.servers.list = Some(list);
        if self.servers.selected().is_none() {
            self.servers.selected = self.servers.all().first().map(|s| s.id.clone());
        }
        // A row may now be another server. Do not leave Enter on it.
        if (SERVER_ITEM_BASE..SERVER_ITEM_END).contains(&self.focus) {
            self.focus = SERVERS_REFRESH;
        }
    }

    /// The launcher's font has no emoji or CJK. Leave those out instead of drawing empty boxes.
    fn keep_drawable(&self, server: &mut Server) {
        let Some(text) = &self.text else {
            return;
        };
        let keep = |s: &str| {
            let known: String = s
                .chars()
                .filter(|c| text.has_glyph(larp_ui::text::Weight::Semibold, *c))
                .collect();
            known.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        server.name = keep(&server.name);
        if server.name.is_empty() {
            server.name = format!("Server {}", &server.id[4..12]);
        }
        server.about = keep(&server.about);
        server.tags = server.tags.iter().map(|tag| keep(tag)).collect();
        server.tags.retain(|tag| !tag.is_empty());
    }

    /// Positions in the whole list of the servers that match the search.
    fn shown_servers(&self) -> Vec<usize> {
        let query = self.settings_search.trim();
        let all = self.servers.all().iter().enumerate();
        all.filter(|(_, s)| s.matches(query))
            .map(|(i, _)| i)
            .collect()
    }

    pub(super) fn server_ids(&self) -> Vec<u32> {
        let shown = self.shown_servers().into_iter();
        shown.map(|i| SERVER_ITEM_BASE + i as u32).collect()
    }

    pub(super) fn select_server(&mut self, id: u32) {
        if let Some(server) = self.servers.all().get((id - SERVER_ITEM_BASE) as usize) {
            self.servers.selected = Some(server.id.clone());
        }
    }

    pub(super) fn can_join_server(&self) -> bool {
        self.servers.installed
            && self.servers.selected().is_some()
            && !self.game_running
            && self.launch.is_none()
    }

    pub(super) fn activate_server(&mut self, id: u32) -> Result<Action> {
        match id {
            SERVERS_REFRESH => {
                self.check_americasm();
                self.scroll = 0.;
                self.load_servers();
            }
            AMERICASM_SITE => return Ok(Action::Draft(servers::SITE_URL.into())),
            SERVER_JOIN => {
                self.check_americasm();
                ensure!(
                    !self.game_running && self.launch.is_none(),
                    "Close the game first"
                );
                ensure!(self.servers.installed, "Install AmericasM first");
                let server = self.servers.selected().context("Select a server first")?;
                let link = servers::join_link(&server.id).context("Unknown server")?;
                return Ok(Action::JoinServer(link));
            }
            _ => {
                self.select_server(id);
                // A click selects. Enter and A join, as they toggle a mod on the Mods page.
                if self.mode != InputMode::Pointer {
                    return self.activate_server(SERVER_JOIN);
                }
            }
        }
        Ok(Action::None)
    }

    pub(super) fn paint_servers(&mut self, p: &mut Painter, x: f32, y: f32) {
        if self.mode != InputMode::Pointer
            && (SERVER_ITEM_BASE..SERVER_ITEM_END).contains(&self.focus)
        {
            self.select_server(self.focus);
        }
        self.back(p, x, y, "Servers");
        self.search_bar(
            p,
            Rect::new(x + 420., y + 105., 392., BTN_MD),
            "Search servers… (/)",
            false,
        );
        let refresh = if self.servers.loading() {
            "Loading…"
        } else {
            "Refresh"
        };
        self.button(
            p,
            SERVERS_REFRESH,
            Rect::new(x + SIDE_X, y + 105., SIDE_W, BTN_MD),
            refresh,
            false,
        );
        self.paint_server_list(p, x, y);
        self.paint_server_details(p, x, y);
        self.paint_americasm(p, x, y);
        if !self.toast_visible() {
            let join = match self.mode {
                InputMode::Gamepad => "A Join  ·  Up/Down Servers  ·  LB/RB Tabs  ·  B Home",
                InputMode::Keyboard => {
                    "Enter Join  ·  Up/Down Servers  ·  Ctrl+F Search  ·  Esc Home"
                }
                InputMode::Pointer => {
                    "Public list from americasm.tech · names and descriptions are written by the server owners"
                }
            };
            label(p, join, x + LIST_X, y + 778., font::CAPTION, SUB);
        }
    }

    pub(super) fn server_list_message(&self) -> Option<String> {
        Some(match &self.servers.list {
            None => "Loading servers…".into(),
            Some(Err(ListError::Unreachable(_))) => {
                "Could not load the server list. Check your connection, then select Refresh.".into()
            }
            Some(Err(ListError::Unreadable)) => {
                "The server list could not be read. Try Refresh again later.".into()
            }
            Some(Ok(list)) if list.is_empty() => "No public servers are online right now.".into(),
            Some(Ok(_)) if self.shown_servers().is_empty() => {
                format!("No servers match \"{}\"", self.settings_search.trim())
            }
            Some(Ok(_)) => return None,
        })
    }

    fn paint_server_list(&mut self, p: &mut Painter, x: f32, y: f32) {
        let shown = self.shown_servers();
        let view = BOTTOM - LIST_TOP;
        self.scroll_max = (shown.len() as f32 * ROW_STRIDE - view).max(0.);
        if std::mem::take(&mut self.reveal)
            && let Some(at) = shown
                .iter()
                .position(|i| SERVER_ITEM_BASE + *i as u32 == self.focus)
        {
            let top = at as f32 * ROW_STRIDE;
            self.scroll = self.scroll.clamp(top + ROW_STRIDE - view, top);
        }
        self.scroll = self.scroll.clamp(0., self.scroll_max);
        let target = self.scroll;
        let sc = self.spring(902, target, target, SPRING_GENTLE);
        let clip = Rect::new(x + LIST_X - 8., y + LIST_TOP, LIST_W + 16., view);
        p.push_clip(clip);
        if let Some(message) = self.server_list_message() {
            let r = Rect::new(x + LIST_X, y + LIST_TOP, LIST_W, 64.);
            boxy(p, r, PANEL.with_alpha(200));
            let text = fit(p, &message, r.w - 40., font::LABEL);
            label(p, &text, r.x + 20., r.y + 38., font::LABEL, SUB);
        }
        for (n, i) in shown.into_iter().enumerate() {
            let top = y + LIST_TOP + n as f32 * ROW_STRIDE - sc;
            if top + ROW_H >= clip.y && top <= clip.bottom() {
                self.paint_server_row(p, Rect::new(x + LIST_X, top, LIST_W, ROW_H), i, clip);
            }
        }
        self.finish_list(p, clip, sc);
    }

    fn paint_server_row(&mut self, p: &mut Painter, r: Rect, i: usize, clip: Rect) {
        let id = SERVER_ITEM_BASE + i as u32;
        let server = self.servers.all()[i].clone();
        let selected = self.servers.selected.as_ref() == Some(&server.id);
        let hot = self.highlighted(id);
        p.rect(
            r,
            PANEL.with_alpha(if selected || hot { 248 } else { 222 }),
            RADIUS_MD,
        );
        p.border(
            r,
            if selected { CYAN } else { LINE },
            if selected { 1.5 } else { 1. },
            RADIUS_MD,
            None,
        );
        let players = format!("{} / {}", server.players, server.places);
        let ink = if server.players > 0 { CYAN } else { SUB };
        p.text_right(&players, r.right() - 16., r.y + 30., font::BODY, ink, true);
        let mut right = r.right() - 28. - p.measure(&players, font::BODY, true);
        for (on, text, color) in [
            (server.full(), "Full", PINK),
            (server.whitelist, "Whitelist", AMBER),
        ] {
            if on {
                let w = p.measure(text, font::CAPTION, false) + 22.;
                right -= w;
                tag(p, Rect::new(right, r.y + 11., w, 26.), text, color);
                right -= 8.;
            }
        }
        let name = fit(p, &server.name, right - r.x - 20., font::BODY);
        label(p, &name, r.x + 16., r.y + 30., font::BODY, WHITE);
        let below = if server.about.is_empty() {
            server.tags.join(" · ")
        } else {
            server.about
        };
        let below = fit(p, &below, r.w - 32., font::CAPTION_REG);
        label(p, &below, r.x + 16., r.y + 56., font::CAPTION_REG, SUB);
        // Only the part inside the list answers the pointer.
        let top = r.y.max(clip.y);
        let hit = Rect::new(r.x, top, r.w, r.bottom().min(clip.bottom()) - top);
        if hit.h >= 12. {
            p.hit(id, Part::Row, hit);
            self.mark(p, id, hit);
        }
    }

    fn paint_server_details(&mut self, p: &mut Painter, x: f32, y: f32) {
        let r = Rect::new(x + SIDE_X, y + LIST_TOP, SIDE_W, 346.);
        boxy(p, r, PANEL.with_alpha(238));
        let (left, w) = (r.x + 16., r.w - 32.);
        label(p, "SELECTED SERVER", left, r.y + 24., font::CAPTION, PINK);
        let Some(server) = self.servers.selected().cloned() else {
            label(p, "None", left, r.y + 56., font::BODY, SUB);
            return;
        };
        let mut top = r.y + 56.;
        for line in wrap_clamped(p, &server.name, w, font::HEADING, 2) {
            label(p, &line, left, top, font::HEADING, WHITE);
            top += font::HEADING.line;
        }
        let mut facts = format!("{} of {} players", server.players, server.places);
        if server.full() {
            facts += " · Full";
        }
        if server.whitelist {
            facts += " · Whitelist";
        }
        label(p, &facts, left, top, font::LABEL, CYAN);
        top += 26.;
        if !server.tags.is_empty() {
            let tags = fit(p, &server.tags.join(" · "), w, font::CAPTION);
            label(p, &tags, left, top, font::CAPTION, AMBER);
            top += 26.;
        }
        let button = Rect::new(left, r.bottom() - 56., w, BTN_MD);
        let lines = ((button.y - 8. - top) / font::CAPTION_REG.line) as usize + 1;
        for line in wrap_clamped(p, &server.about, w, font::CAPTION_REG, lines) {
            label(p, &line, left, top, font::CAPTION_REG, SUB);
            top += font::CAPTION_REG.line;
        }
        self.button(p, SERVER_JOIN, button, "Join in AmericasM", true);
    }

    fn paint_americasm(&mut self, p: &mut Painter, x: f32, y: f32) {
        let r = Rect::new(
            x + SIDE_X,
            y + LIST_TOP + 356.,
            SIDE_W,
            BOTTOM - LIST_TOP - 356.,
        );
        boxy(p, r, PANEL.with_alpha(238));
        let (left, w) = (r.x + 16., r.w - 32.);
        label(p, "ABOUT AMERICASM", left, r.y + 24., font::CAPTION, PINK);
        p.wrap(
            "A separate multiplayer program. Join opens it and it connects by itself, with its own runner and settings, not the ones from this launcher.",
            left,
            r.y + 50.,
            w,
            font::CAPTION_REG,
            SUB,
        );
        let line = r.bottom() - 56.;
        if self.servers.installed {
            label(
                p,
                "Installed on this PC",
                left,
                line + 26.,
                font::LABEL,
                GREEN,
            );
        } else {
            let site = Rect::new(r.right() - 176., line, 160., BTN_MD);
            label(p, "Not installed", left, line + 26., font::LABEL, AMBER);
            self.button(p, AMERICASM_SITE, site, "Get AmericasM", false);
        }
    }
}
