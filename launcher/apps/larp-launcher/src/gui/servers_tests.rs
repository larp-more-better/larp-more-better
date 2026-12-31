use super::*;
use larp_launcher::servers::{LIST_URL, ListError, SITE_URL, Server};

pub(super) fn servers(count: u32) -> Vec<Server> {
    (0..count)
        .map(|n| Server {
            id: format!("cta:{n:032x}"),
            name: format!("Server {n} with quite a long name for a narrow row in the list"),
            about: "Jobs, homes and vehicles for everybody. ".repeat(6),
            tags: vec!["freeroam".into(), "english".into(), format!("tag{n}")],
            players: count - n,
            places: count,
            whitelist: n % 2 == 0,
        })
        .collect()
}

struct ListHttp {
    calls: Arc<AtomicUsize>,
    answer: Option<&'static str>,
}

impl updater::HttpClient for ListHttp {
    fn get_bytes(&self, url: &str, _max_bytes: usize) -> Result<Vec<u8>> {
        assert_eq!(url, LIST_URL);
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.answer.context("offline")?.into())
    }
}

fn serve(a: &mut AppState, answer: Option<&'static str>) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    a.http = Arc::new(ListHttp {
        calls: calls.clone(),
        answer,
    });
    calls
}

fn wait_for_list(a: &mut AppState) -> Result<()> {
    while a.servers.loading() {
        std::thread::sleep(Duration::from_millis(5));
        a.poll()?;
    }
    frame(a)
}

/// The Servers page with three servers and AmericasM installed, without the network or the registry.
fn page(dir: &Path) -> Result<AppState> {
    let mut a = app(dir)?;
    a.show_servers(Ok(servers(3)));
    a.servers.installed = true;
    click(&mut a, SERVERS)?;
    frame(&mut a)?;
    Ok(a)
}

#[test]
fn list_is_loaded_only_when_the_page_opens_and_not_again_within_a_minute() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = app(d.path())?;
    let calls = serve(&mut a, Some("[]"));
    a.smoke = false;
    for page in PAGES {
        a.goto(page);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    a.goto(Page::Servers);
    assert!(a.polling() && !a.available(SERVERS_REFRESH));
    wait_for_list(&mut a)?;
    a.goto(Page::Home);
    a.goto(Page::Servers);
    assert!(!a.servers.loading());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    a.activate(SERVERS_REFRESH, 1, None)?;
    wait_for_list(&mut a)?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn every_state_of_the_list_has_its_message() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = app(d.path())?;
    a.goto(Page::Servers);
    for (list, message) in [
        (None, "Loading"),
        (
            Some(Err(ListError::Unreachable("HTTP 503".into()))),
            "Could not load",
        ),
        (Some(Err(ListError::Unreadable)), "could not be read"),
        (Some(Ok(vec![])), "No public servers"),
    ] {
        if let Some(list) = list {
            a.show_servers(list);
        }
        frame(&mut a)?;
        assert!(a.server_list_message().is_some_and(|m| m.contains(message)));
        assert!(!a.can_join_server());
    }
    a.show_servers(Ok(servers(3)));
    assert_eq!(a.server_list_message(), None);
    // A failed load is tried again when the page opens.
    let calls = serve(&mut a, None);
    a.servers.loaded = None;
    a.smoke = false;
    a.goto(Page::Servers);
    wait_for_list(&mut a)?;
    a.goto(Page::Servers);
    wait_for_list(&mut a)?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn join_opens_the_selected_server_in_americasm() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = page(d.path())?;
    let link = |n: u32| Action::JoinServer(format!("americasm://connect/cta:{n:032x}"));
    assert_eq!(click(&mut a, SERVER_JOIN)?, link(0));
    assert_eq!(click(&mut a, SERVER_ITEM_BASE + 2)?, Action::None);
    frame(&mut a)?;
    assert_eq!(click(&mut a, SERVER_JOIN)?, link(2));
    // From the keyboard, Enter joins the row in focus.
    a.focus = SERVER_ITEM_BASE;
    a.input(Input::Key(40))?;
    assert_eq!(a.input(Input::Key(13))?, link(1));

    a.game_running = true;
    assert!(!a.available(SERVER_JOIN));
    let refused = a.activate(SERVER_JOIN, 1, None).unwrap_err();
    assert_eq!(refused.to_string(), "Close the game first");
    a.game_running = false;
    a.servers.installed = false;
    frame(&mut a)?;
    let refused = click(&mut a, SERVER_JOIN).unwrap_err();
    assert_eq!(refused.to_string(), "Install AmericasM first");
    assert_eq!(
        click(&mut a, AMERICASM_SITE)?,
        Action::Draft(SITE_URL.into())
    );
    assert_eq!(a.input(Input::Key(27))?, Action::None);
    assert_eq!(a.page, Page::Home);
    Ok(())
}

#[test]
fn search_filters_servers_without_leaving_the_page() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = page(d.path())?;
    a.input(Input::Search)?;
    assert_eq!(a.page, Page::Servers);
    for c in "TAG1".chars() {
        a.input(Input::Char(c))?;
    }
    frame(&mut a)?;
    assert_eq!(a.server_ids(), [SERVER_ITEM_BASE + 1]);
    a.input(Input::Char('x'))?;
    frame(&mut a)?;
    assert_eq!(
        a.server_list_message().unwrap(),
        "No servers match \"TAG1x\""
    );
    a.input(Input::Key(27))?;
    assert_eq!(a.server_ids().len(), 3);
    assert_eq!(a.page, Page::Servers);
    Ok(())
}

#[test]
fn characters_without_a_glyph_are_left_out_and_refresh_moves_focus_off_rows() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = page(d.path())?;
    a.focus = SERVER_ITEM_BASE;
    let mut list = servers(2);
    list[0].name = "🌴 Vice 🌴 Nights".into();
    list[1].name = "🌴🌴".into();
    a.show_servers(Ok(list));
    assert_eq!(a.servers.all()[0].name, "Vice Nights");
    assert_eq!(a.servers.all()[1].name, "Server 00000000");
    assert_eq!(a.focus, SERVERS_REFRESH);
    frame(&mut a)
}
