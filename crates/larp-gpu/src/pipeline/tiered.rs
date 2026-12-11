use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const BOOT_FILE: &str = "boot-pipelines.txt";
const DRAWN_FILE: &str = "drawn-pipelines.txt";
const BOOT_KEPT: usize = 16_384;
const BG_THREADS_MOST: usize = 2;
const END_WAIT: Duration = Duration::from_secs(2);
const SAVE_EVERY_MS: u64 = 60_000;

/// How many listed recipes the hold queues. Without a positive integer limit,
/// the hold queues the whole list.
pub(super) fn parse_limit(value: Option<&str>) -> Option<usize> {
    value?.trim().parse::<usize>().ok().filter(|n| *n > 0)
}

/// What `LARP_PSO_BOOT_LIMIT` asks of this run ([`parse_limit`]).
pub(super) fn limit() -> Option<usize> {
    static LIMIT: OnceLock<Option<usize>> = OnceLock::new();
    *LIMIT.get_or_init(|| parse_limit(std::env::var("LARP_PSO_BOOT_LIMIT").ok().as_deref()))
}

/// `LARP_PSO_BG_DRAIN`'s value: whether the recipes left out of the hold are made in the
/// background after it. Unset, `1`, `on`, `true` and `yes` enable it.
pub(super) fn parse_bg_drain(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// `LARP_PSO_BG_THREADS`'s value: 1 or 2 background threads, 1 when unset or anything else.
pub(super) fn parse_bg_threads(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(1, |n| n.clamp(1, BG_THREADS_MOST))
}

/// `LARP_PSO_BG_PRIORITY`'s value: whether the background threads run at idle priority
/// (`idle`), below normal otherwise.
pub(super) fn parse_bg_idle(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("idle"))
}

/// What the environment asks of the background drain: whether it runs, on how many threads
/// and whether at idle priority.
pub(super) fn bg_drain() -> (bool, usize, bool) {
    let read = |name: &str| std::env::var(name).ok();
    (
        parse_bg_drain(read("LARP_PSO_BG_DRAIN").as_deref()),
        parse_bg_threads(read("LARP_PSO_BG_THREADS").as_deref()),
        parse_bg_idle(read("LARP_PSO_BG_PRIORITY").as_deref()),
    )
}

/// Keys one a line in the text's order, each once; blank lines and `#` lines skipped.
pub(super) fn keys_in_order(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter(|line| seen.insert(*line))
        .map(str::to_owned)
        .collect()
}

fn read_keys(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|text| keys_in_order(&text))
        .unwrap_or_default()
}

/// The key lists the hold's graphics recipes are ranked by, first to last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Ranked {
    pub(super) seed: Vec<String>,
    pub(super) boot: Vec<String>,
    pub(super) drawn: Vec<String>,
}

impl Ranked {
    /// Read from the file `LARP_PSO_BOOT_SEED` names and from the cache folder's lists of
    /// the last runs' first asks and of all drawn pipelines; a missing file ranks nothing.
    pub(super) fn read(dir: Option<&Path>) -> Ranked {
        let seed = std::env::var("LARP_PSO_BOOT_SEED")
            .ok()
            .filter(|path| !path.trim().is_empty());
        Ranked {
            seed: seed
                .map(|path| read_keys(Path::new(path.trim())))
                .unwrap_or_default(),
            boot: dir
                .map(|dir| read_keys(&dir.join(BOOT_FILE)))
                .unwrap_or_default(),
            drawn: dir
                .map(|dir| read_keys(&dir.join(DRAWN_FILE)))
                .unwrap_or_default(),
        }
    }
}

/// One listed recipe as the selection sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Recipe<'a> {
    pub(super) key: &'a str,
    pub(super) compute: bool,
    pub(super) quad: bool,
}

/// Which listed recipes the hold queues, by index in queue order, and where they came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) sync: Vec<usize>,
    pub(super) compute: u64,
    pub(super) quad_bases: u64,
    pub(super) from_seed: u64,
    pub(super) from_boot: u64,
    pub(super) from_drawn: u64,
    pub(super) from_list_order: u64,
    pub(super) repeated: u64,
    pub(super) drawn_total: u64,
    pub(super) drawn_in_sync: u64,
}

impl Selection {
    /// Host pipelines the hold queues: the chosen recipes and a quad mask variant for each
    /// chosen recipe that has one.
    pub(super) fn queued(&self) -> u64 {
        self.sync.len() as u64 + self.quad_bases
    }
}

/// Chooses the recipes the hold queues: every compute recipe and every graphics recipe with
/// a quad mask variant, then graphics recipes up to `limit` host pipelines in all, ranked by
/// `ranked`'s lists in turn and by the list's own order after them. The same input always
/// gives the same choice.
pub(super) fn select(recipes: &[Recipe<'_>], limit: usize, ranked: &Ranked) -> Selection {
    let mut first: HashMap<&str, usize> = HashMap::with_capacity(recipes.len());
    let mut selection = Selection::default();
    for (index, recipe) in recipes.iter().enumerate() {
        if first.contains_key(recipe.key) {
            selection.repeated += 1;
        } else {
            first.insert(recipe.key, index);
        }
    }
    let mut chosen = vec![false; recipes.len()];
    let unique = |index: usize| first.get(recipes[index].key) == Some(&index);
    for (index, recipe) in recipes.iter().enumerate() {
        if recipe.compute && unique(index) {
            chosen[index] = true;
            selection.sync.push(index);
            selection.compute += 1;
        }
    }
    for (index, recipe) in recipes.iter().enumerate() {
        if recipe.quad && !recipe.compute && unique(index) {
            chosen[index] = true;
            selection.sync.push(index);
            selection.quad_bases += 1;
        }
    }
    let mut left = (limit as u64).saturating_sub(selection.queued());
    let sources = [&ranked.seed, &ranked.boot, &ranked.drawn];
    let mut taken = [0u64; 3];
    for (source, taken) in sources.into_iter().zip(&mut taken) {
        for key in source {
            if left == 0 {
                break;
            }
            let Some(&index) = first.get(key.as_str()) else {
                continue;
            };
            if chosen[index] || recipes[index].compute {
                continue;
            }
            chosen[index] = true;
            selection.sync.push(index);
            *taken += 1;
            left -= 1;
        }
    }
    [
        selection.from_seed,
        selection.from_boot,
        selection.from_drawn,
    ] = taken;
    for index in 0..recipes.len() {
        if left == 0 {
            break;
        }
        if chosen[index] || !unique(index) {
            continue;
        }
        chosen[index] = true;
        selection.sync.push(index);
        selection.from_list_order += 1;
        left -= 1;
    }
    for key in &ranked.drawn {
        if let Some(&index) = first.get(key.as_str())
            && !recipes[index].compute
        {
            selection.drawn_total += 1;
            selection.drawn_in_sync += u64::from(chosen[index]);
        }
    }
    selection
}

enum Tiers<T> {
    Off,
    Selecting(Vec<(String, T)>),
    Selected(HashMap<String, bool>),
}

/// Which of the title's creations wait for a first draw instead of being queued: the
/// graphics recipes the list names and the hold left out.
pub(super) struct Deferral<T> {
    on: AtomicBool,
    tiers: Mutex<Tiers<T>>,
}

impl<T> Deferral<T> {
    pub(super) const fn new() -> Self {
        Self {
            on: AtomicBool::new(false),
            tiers: Mutex::new(Tiers::Off),
        }
    }

    /// Whether a tiered start is under way or done: never without [`Deferral::begin`].
    pub(super) fn active(&self) -> bool {
        self.on.load(Relaxed)
    }

    /// Starts a tiered start: creations wait from now until [`Deferral::selected`] says
    /// which the list names.
    pub(super) fn begin(&self) {
        *self.tiers.lock().unwrap_or_else(|e| e.into_inner()) = Tiers::Selecting(Vec::new());
        self.on.store(true, Relaxed);
    }

    /// Whether the title's creation of the recipe with `key` is queued now: always without
    /// a tiered start and for a compute recipe; during the selection it is kept (`held`)
    /// for [`Deferral::selected`]; after it only a recipe the list does not name is.
    pub(super) fn queues(&self, key: &str, compute: bool, held: impl FnOnce() -> T) -> bool {
        if compute || !self.active() {
            return true;
        }
        match &mut *self.tiers.lock().unwrap_or_else(|e| e.into_inner()) {
            Tiers::Off => true,
            Tiers::Selecting(early) => {
                early.push((key.to_owned(), held()));
                false
            }
            Tiers::Selected(listed) => !listed.contains_key(key),
        }
    }

    /// Ends the selection with every listed key and whether the hold queued it; gives back
    /// the creations kept meanwhile that the list does not name, for queueing.
    pub(super) fn selected(&self, listed: HashMap<String, bool>) -> Vec<T> {
        let mut tiers = self.tiers.lock().unwrap_or_else(|e| e.into_inner());
        let early = match std::mem::replace(&mut *tiers, Tiers::Off) {
            Tiers::Selecting(early) => early,
            Tiers::Off | Tiers::Selected(_) => Vec::new(),
        };
        let unlisted = early
            .into_iter()
            .filter(|(key, _)| !listed.contains_key(key))
            .map(|(_, held)| held)
            .collect();
        *tiers = Tiers::Selected(listed);
        unlisted
    }

    /// Whether the list names the recipe with `key` and the hold left it out.
    pub(super) fn deferred(&self, key: &str) -> bool {
        self.active()
            && matches!(
                &*self.tiers.lock().unwrap_or_else(|e| e.into_inner()),
                Tiers::Selected(listed) if listed.get(key) == Some(&false)
            )
    }
}

/// The title's creations of this run ([`Deferral`]).
pub(super) static CREATIONS: Deferral<Arc<super::make::Pending>> = Deferral::new();

/// Whether this run starts tiered ([`Deferral::active`]).
pub(super) fn active() -> bool {
    CREATIONS.active()
}

/// What the background drain did.
#[derive(Debug, Default)]
pub(super) struct BgCounts {
    pub(super) visited: AtomicU64,
    pub(super) loaded: AtomicU64,
    pub(super) compiled: AtomicU64,
    pub(super) skipped: AtomicU64,
}

/// Makes `items` from `next` on until they run out or `cancel` is set, calling `wait` before
/// each; `make` gives the pipelines it created from a blob and compiled, or `None` for an
/// item something else made or asked for meanwhile. Whether it ran out (not cancelled).
pub(super) fn drain<T>(
    items: &[T],
    next: &AtomicUsize,
    cancel: &AtomicBool,
    counts: &BgCounts,
    mut wait: impl FnMut(),
    mut make: impl FnMut(&T) -> Option<(u64, u64)>,
) -> bool {
    loop {
        if cancel.load(Relaxed) {
            return false;
        }
        wait();
        if cancel.load(Relaxed) {
            return false;
        }
        let Some(item) = items.get(next.fetch_add(1, Relaxed)) else {
            return true;
        };
        counts.visited.fetch_add(1, Relaxed);
        match make(item) {
            Some((loaded, compiled)) => {
                counts.loaded.fetch_add(loaded, Relaxed);
                counts.compiled.fetch_add(compiled, Relaxed);
            }
            None => {
                counts.skipped.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Waits until `finished` or for `limit`, whichever is first; whether it finished.
pub(super) fn wait_finished(finished: impl Fn() -> bool, limit: Duration) -> bool {
    let began = Instant::now();
    while !finished() {
        if began.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Whether the blob folder `entries` holds at least one entry.
pub(super) fn holds_entries(entries: &Path) -> bool {
    std::fs::read_dir(entries).is_ok_and(|folders| {
        folders.flatten().any(|folder| {
            std::fs::read_dir(folder.path()).is_ok_and(|mut files| files.next().is_some())
        })
    })
}

/// The next start's boot list: this run's first asks in order, then `earlier`'s keys this
/// run did not ask for, `kept` keys at most, one a line.
pub(super) fn boot_text(asked: &[String], earlier: &[String], kept: usize) -> String {
    let mut seen = HashSet::new();
    let mut text = String::new();
    for key in asked
        .iter()
        .chain(earlier)
        .filter(|key| seen.insert(key.as_str()))
        .take(kept)
    {
        text.push_str(key);
        text.push('\n');
    }
    text
}

pub(super) static BG: BgCounts = BgCounts {
    visited: AtomicU64::new(0),
    loaded: AtomicU64::new(0),
    compiled: AtomicU64::new(0),
    skipped: AtomicU64::new(0),
};
pub(super) static CANCEL: AtomicBool = AtomicBool::new(false);
static SYNC: AtomicU64 = AtomicU64::new(0);
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static ONDEMAND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static HOLD_MS: AtomicU64 = AtomicU64::new(0);
static HOLD_BEGAN: OnceLock<Instant> = OnceLock::new();
static OFF_BECAUSE: OnceLock<&'static str> = OnceLock::new();
static BG_THREADS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

thread_local! {
    static IN_BG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The hold began, with a limit asked for.
pub(super) fn hold_began() {
    HOLD_BEGAN.get_or_init(Instant::now);
}

/// The limit asked for is not applied in this run, and why.
pub(super) fn off_because(why: &'static str) {
    let _ = OFF_BECAUSE.set(why);
}

/// The hold queued `sync` host pipelines and left `deferred` listed recipes on disk.
pub(super) fn selected(sync: u64, deferred: u64) {
    SYNC.store(sync, Relaxed);
    DEFERRED.store(deferred, Relaxed);
}

/// The hold ended: says the counters, if a limit was asked for.
pub(super) fn hold_ended() {
    if limit().is_none() {
        return;
    }
    if let Some(began) = HOLD_BEGAN.get() {
        HOLD_MS.store(began.elapsed().as_millis() as u64, Relaxed);
    }
    say("the hold's end");
}

/// This thread is one of the background drain's from now on.
pub(super) fn enter_bg() {
    IN_BG.set(true);
}

/// A deferred recipe a draw asked for was made on this thread: `loaded` from its blob and
/// `compiled` without one. Not counted on a background drain thread.
pub(super) fn made_on_demand(loaded: u64, compiled: u64) {
    if !IN_BG.get() {
        ONDEMAND[0].fetch_add(loaded, Relaxed);
        ONDEMAND[1].fetch_add(compiled, Relaxed);
    }
}

/// Keeps a background drain thread to wait for at the end.
pub(super) fn keep_bg(thread: JoinHandle<()>) {
    BG_THREADS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(thread);
}

/// A background drain thread is done: says the counters.
pub(super) fn bg_done(ran_out: bool, took: Duration) {
    tracing::info!(
        ran_out,
        ms = took.as_millis() as u64,
        "pipelines: tiered boot: a background thread left"
    );
    say(if ran_out {
        "the background drain's end"
    } else {
        "the background drain's stop"
    });
}

/// A draw first asked for the graphics pipeline with `key`: kept for the next start's boot
/// list, if a limit was asked for.
pub(super) fn note_first_ask(key: &str) {
    if limit().is_none() {
        return;
    }
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if asked.len() < BOOT_KEPT {
        asked.push(key.to_owned());
    }
}

fn save_boot_list(dir: &Path) -> std::io::Result<usize> {
    let asked = ASKED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if asked.is_empty() {
        return Ok(0);
    }
    let path = dir.join(BOOT_FILE);
    let text = boot_text(&asked, &read_keys(&path), BOOT_KEPT);
    let part = dir.join(format!("{BOOT_FILE}.tmp"));
    std::fs::write(&part, &text)?;
    std::fs::rename(&part, &path)?;
    Ok(asked.len())
}

fn save_boot_list_saying(dir: PathBuf) {
    match save_boot_list(&dir) {
        Ok(asked) => tracing::debug!(asked, "pipelines: tiered boot: the boot list is saved"),
        Err(e) => tracing::warn!(error = %e, "pipelines: tiered boot: the boot list is not saved"),
    }
}

/// Called once a second by the host's sweep: at most once a minute, when draws first asked
/// for more pipelines since the last time, a thread saves the boot list.
pub(super) fn save_soon(now_ms: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static SAVED: AtomicUsize = AtomicUsize::new(0);
    if limit().is_none() || now_ms < LAST.load(Relaxed) + SAVE_EVERY_MS {
        return;
    }
    let asked = ASKED.lock().unwrap_or_else(|e| e.into_inner()).len();
    let Some(dir) = super::blobs::dir() else {
        return;
    };
    if SAVED.load(Relaxed) == asked {
        return;
    }
    LAST.store(now_ms, Relaxed);
    SAVED.store(asked, Relaxed);
    let dir = dir.clone();
    let _ = std::thread::Builder::new()
        .name("larp-pipelines-boot-list".into())
        .spawn(move || save_boot_list_saying(dir));
}

/// At the end of a run: stops the background drain, waits up to 2 s for the pipelines its
/// threads are at, saves the boot list and says the counters. Nothing without a limit.
pub(super) fn end() {
    if limit().is_none() {
        return;
    }
    CANCEL.store(true, Relaxed);
    let threads = std::mem::take(&mut *BG_THREADS.lock().unwrap_or_else(|e| e.into_inner()));
    let left = wait_finished(|| threads.iter().all(JoinHandle::is_finished), END_WAIT);
    if !left {
        tracing::info!(
            "pipelines: tiered boot: a background thread is still making a pipeline at the end"
        );
    }
    if let Some(dir) = super::blobs::dir() {
        save_boot_list_saying(dir.clone());
    }
    say("the end");
}

fn say(at: &str) {
    tracing::info!(
        tiered_boot_state = OFF_BECAUSE.get().copied().unwrap_or("on"),
        tiered_boot_limit = limit().unwrap_or(0),
        tiered_boot_sync = SYNC.load(Relaxed),
        tiered_boot_deferred = DEFERRED.load(Relaxed),
        tiered_boot_bg = BG.visited.load(Relaxed),
        tiered_boot_bg_loaded = BG.loaded.load(Relaxed),
        tiered_boot_bg_compiled = BG.compiled.load(Relaxed),
        tiered_boot_bg_skipped = BG.skipped.load(Relaxed),
        tiered_boot_ondemand_blob_hits = ONDEMAND[0].load(Relaxed),
        tiered_boot_ondemand_compiled = ONDEMAND[1].load(Relaxed),
        tiered_boot_hold_ms = HOLD_MS.load(Relaxed),
        "pipelines: tiered boot at {at}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAVE2B_AST_SHADER_FINGERPRINT: &str =
        "f49c4690bc26364f1ae8cc86ba9bbe9784bd0ef7c74a969feec5e99e723f9ad2";

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|key| (*key).to_owned()).collect()
    }

    fn graphics(key: &str) -> Recipe<'_> {
        Recipe {
            key,
            compute: false,
            quad: false,
        }
    }

    fn compute(key: &str) -> Recipe<'_> {
        Recipe {
            key,
            compute: true,
            quad: false,
        }
    }

    fn quad(key: &str) -> Recipe<'_> {
        Recipe {
            key,
            compute: false,
            quad: true,
        }
    }

    fn chosen<'a>(recipes: &[Recipe<'a>], selection: &Selection) -> Vec<&'a str> {
        selection
            .sync
            .iter()
            .map(|&index| recipes[index].key)
            .collect()
    }

    #[test]
    fn the_shader_cache_fingerprint_uses_ast_sources_digest_and_wave2b_switches() {
        let mut hash = blake3::Hasher::new();
        hash.update(&crate::shader_cache::ast_sources_digest());
        for name in larp_shader::SWITCHES {
            hash.update(&(name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
        }
        assert_eq!(hash.finalize().to_hex().as_str(), WAVE2B_AST_SHADER_FINGERPRINT);
    }

    #[test]
    fn the_limit_is_off_unless_a_whole_number_above_zero_is_given() {
        for off in [
            None,
            Some("off"),
            Some(""),
            Some("0"),
            Some(" 0 "),
            Some("-1"),
            Some("2.5"),
            Some("all"),
            Some("0x10"),
        ] {
            assert_eq!(parse_limit(off), None, "{off:?}");
        }
        assert_eq!(parse_limit(Some("1")), Some(1));
        assert_eq!(parse_limit(Some(" 2500 ")), Some(2500));
    }

    #[test]
    fn the_background_drain_defaults_on_and_has_one_or_two_threads() {
        assert!(parse_bg_drain(None));
        for off in [Some("off"), Some(""), Some("0"), Some("no"), Some("2")] {
            assert!(!parse_bg_drain(off), "{off:?}");
        }
        for on in ["1", " ON ", "true", "Yes"] {
            assert!(parse_bg_drain(Some(on)), "{on}");
        }
        assert_eq!(parse_bg_threads(None), 1);
        assert_eq!(parse_bg_threads(Some("many")), 1);
        assert_eq!(parse_bg_threads(Some("0")), 1);
        assert_eq!(parse_bg_threads(Some("2")), 2);
        assert_eq!(parse_bg_threads(Some("24")), 2);
        assert!(!parse_bg_idle(None));
        assert!(!parse_bg_idle(Some("below")));
        assert!(parse_bg_idle(Some(" Idle ")));
    }

    #[test]
    fn key_files_keep_their_order_and_each_key_once() {
        assert_eq!(
            keys_in_order("b\n\n# a seed\n a \r\nb\nc"),
            keys(&["b", "a", "c"])
        );
        assert_eq!(keys_in_order(""), Vec::<String>::new());
    }

    #[test]
    fn every_compute_and_quad_recipe_is_queued_whatever_the_limit() {
        let recipes = [
            graphics("g0"),
            compute("c0"),
            quad("q0"),
            graphics("g1"),
            compute("c1"),
            quad("q1"),
        ];
        let selection = select(&recipes, 1, &Ranked::default());
        assert_eq!(chosen(&recipes, &selection), ["c0", "c1", "q0", "q1"]);
        assert_eq!((selection.compute, selection.quad_bases), (2, 2));
        assert_eq!(selection.queued(), 6);
        assert_eq!(selection.from_list_order, 0);
    }

    #[test]
    fn graphics_fill_the_limit_by_seed_then_boot_list_then_drawn_then_list_order() {
        let recipes = [
            graphics("g0"),
            graphics("g1"),
            graphics("g2"),
            graphics("g3"),
            graphics("g4"),
            graphics("g5"),
            compute("c0"),
        ];
        let ranked = Ranked {
            seed: keys(&["g4", "not listed", "c0"]),
            boot: keys(&["g2", "g4"]),
            drawn: keys(&["g5", "g2", "g1"]),
        };
        let selection = select(&recipes, 5, &ranked);
        assert_eq!(chosen(&recipes, &selection), ["c0", "g4", "g2", "g5", "g1"]);
        assert_eq!(
            (
                selection.from_seed,
                selection.from_boot,
                selection.from_drawn,
                selection.from_list_order
            ),
            (1, 1, 2, 0)
        );
        assert_eq!((selection.drawn_total, selection.drawn_in_sync), (3, 3));

        let wider = select(&recipes, 6, &ranked);
        assert_eq!(
            chosen(&recipes, &wider),
            ["c0", "g4", "g2", "g5", "g1", "g0"]
        );
        assert_eq!(wider.from_list_order, 1);

        let narrow = select(&recipes, 3, &ranked);
        assert_eq!(chosen(&recipes, &narrow), ["c0", "g4", "g2"]);
        assert_eq!((narrow.drawn_total, narrow.drawn_in_sync), (3, 1));
    }

    #[test]
    fn a_quad_recipe_counts_twice_toward_the_limit() {
        let recipes = [quad("q0"), graphics("g0"), graphics("g1"), graphics("g2")];
        let selection = select(&recipes, 4, &Ranked::default());
        assert_eq!(chosen(&recipes, &selection), ["q0", "g0", "g1"]);
        assert_eq!(selection.queued(), 4);
    }

    #[test]
    fn a_limit_of_the_whole_list_or_more_queues_every_recipe_once() {
        let recipes = [
            graphics("g0"),
            compute("c0"),
            quad("q0"),
            graphics("g0"),
            graphics("g1"),
            compute("c0"),
        ];
        for limit in [5, 6, usize::MAX] {
            let selection = select(
                &recipes,
                limit,
                &Ranked {
                    drawn: keys(&["g1"]),
                    ..Ranked::default()
                },
            );
            let mut all = chosen(&recipes, &selection);
            all.sort_unstable();
            assert_eq!(all, ["c0", "g0", "g1", "q0"], "{limit}");
            assert_eq!(selection.repeated, 2);
            assert_eq!(selection.sync, [1, 2, 4, 0]);
        }
    }

    #[test]
    fn the_same_input_gives_the_same_choice() {
        let names: Vec<String> = (0..500)
            .map(|i| format!("{:032x}", (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15)))
            .collect();
        let recipes: Vec<Recipe<'_>> = names
            .iter()
            .enumerate()
            .map(|(i, key)| Recipe {
                key,
                compute: i % 17 == 0,
                quad: i % 41 == 3,
            })
            .collect();
        let ranked = Ranked {
            seed: names.iter().rev().step_by(13).cloned().collect(),
            boot: names.iter().step_by(7).cloned().collect(),
            drawn: names.iter().rev().step_by(3).cloned().collect(),
        };
        let first = select(&recipes, 120, &ranked);
        assert_eq!(first.queued(), 120);
        for _ in 0..20 {
            assert_eq!(select(&recipes, 120, &ranked), first);
        }
    }

    #[test]
    fn without_a_tiered_start_every_creation_is_queued_and_none_is_deferred() {
        let creations: Deferral<u32> = Deferral::new();
        assert!(!creations.active());
        for (key, compute) in [("g0", false), ("c0", true), ("g1", false)] {
            assert!(creations.queues(key, compute, || unreachable!()));
            assert!(!creations.deferred(key));
        }
        assert!(!active());
        assert!(!CREATIONS.deferred("g0"));
    }

    #[test]
    fn creations_wait_for_the_selection_and_only_the_unlisted_are_queued_after_it() {
        let creations: Deferral<u32> = Deferral::new();
        creations.begin();
        assert!(creations.active());
        assert!(creations.queues("c0", true, || unreachable!()));
        assert!(!creations.queues("listed in sync", false, || 1));
        assert!(!creations.queues("listed left out", false, || 2));
        assert!(!creations.queues("new", false, || 3));
        assert!(!creations.deferred("listed left out"));
        let listed = HashMap::from([
            ("listed in sync".to_owned(), true),
            ("listed left out".to_owned(), false),
        ]);
        assert_eq!(creations.selected(listed), [3]);
        assert!(!creations.queues("listed in sync", false, || unreachable!()));
        assert!(!creations.queues("listed left out", false, || unreachable!()));
        assert!(creations.queues("newer", false, || unreachable!()));
        assert!(creations.queues("c1", true, || unreachable!()));
        assert!(creations.deferred("listed left out"));
        assert!(!creations.deferred("listed in sync"));
        assert!(!creations.deferred("new"));
    }

    #[test]
    fn the_drain_makes_every_item_once_on_two_threads_and_counts_what_was_made() {
        let items: Vec<u32> = (0..1000).collect();
        let next = AtomicUsize::new(0);
        let cancel = AtomicBool::new(false);
        let counts = BgCounts::default();
        let made = Mutex::new(Vec::new());
        let ran_out: Vec<bool> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        drain(
                            &items,
                            &next,
                            &cancel,
                            &counts,
                            || {},
                            |item| {
                                made.lock().unwrap().push(*item);
                                match item % 4 {
                                    0 => None,
                                    1 => Some((1, 0)),
                                    2 => Some((0, 1)),
                                    _ => Some((0, 0)),
                                }
                            },
                        )
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect()
        });
        assert_eq!(ran_out, [true, true]);
        let mut made = made.into_inner().unwrap();
        made.sort_unstable();
        assert_eq!(made, items);
        let read = |count: &AtomicU64| count.load(Relaxed);
        assert_eq!(
            (
                read(&counts.visited),
                read(&counts.loaded),
                read(&counts.compiled),
                read(&counts.skipped)
            ),
            (1000, 250, 250, 250)
        );
    }

    #[test]
    fn a_cancelled_drain_stops_before_its_next_item_and_leaves_the_rest() {
        let items: Vec<u32> = (0..100).collect();
        let next = AtomicUsize::new(0);
        let cancel = AtomicBool::new(false);
        let counts = BgCounts::default();
        let mut made = Vec::new();
        let ran_out = drain(
            &items,
            &next,
            &cancel,
            &counts,
            || {},
            |item| {
                made.push(*item);
                if *item == 9 {
                    cancel.store(true, Relaxed);
                }
                Some((1, 0))
            },
        );
        assert!(!ran_out);
        assert_eq!(made, (0..10).collect::<Vec<u32>>());
        assert_eq!(counts.visited.load(Relaxed), 10);
        assert_eq!(next.load(Relaxed), 10);

        let before = AtomicBool::new(true);
        let untouched = BgCounts::default();
        assert!(!drain(
            &items,
            &AtomicUsize::new(0),
            &before,
            &untouched,
            || {},
            |_| unreachable!()
        ));
        assert_eq!(untouched.visited.load(Relaxed), 0);
    }

    #[test]
    fn a_drain_cancelled_while_it_waits_makes_nothing_more() {
        let items = [1u32, 2, 3];
        let cancel = AtomicBool::new(false);
        let counts = BgCounts::default();
        let mut waits = 0;
        let mut made = Vec::new();
        let ran_out = drain(
            &items,
            &AtomicUsize::new(0),
            &cancel,
            &counts,
            || {
                waits += 1;
                if waits == 2 {
                    cancel.store(true, Relaxed);
                }
            },
            |item| {
                made.push(*item);
                Some((0, 0))
            },
        );
        assert!(!ran_out);
        assert_eq!(made, [1]);
        assert_eq!(waits, 2);
    }

    #[test]
    fn the_end_waits_for_a_thread_at_a_pipeline_but_not_past_its_limit() {
        let cancel = Arc::new(AtomicBool::new(false));
        let stuck = Arc::new(AtomicBool::new(true));
        let quick = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                let items = [0u32; 64];
                drain(
                    &items,
                    &AtomicUsize::new(0),
                    &cancel,
                    &BgCounts::default(),
                    || {},
                    |_| {
                        std::thread::sleep(Duration::from_millis(2));
                        Some((0, 0))
                    },
                )
            })
        };
        let slow = {
            let stuck = stuck.clone();
            std::thread::spawn(move || {
                while stuck.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        cancel.store(true, Relaxed);
        assert!(wait_finished(
            || quick.is_finished(),
            Duration::from_secs(5)
        ));
        assert!(!quick.join().unwrap());
        let began = Instant::now();
        assert!(!wait_finished(
            || slow.is_finished(),
            Duration::from_millis(50)
        ));
        assert!(began.elapsed() < Duration::from_secs(2));
        stuck.store(false, Relaxed);
        slow.join().unwrap();
    }

    #[test]
    fn the_boot_list_puts_this_runs_first_asks_before_the_earlier_ones_and_is_capped() {
        let asked = keys(&["m1", "m0", "w0"]);
        let earlier = keys(&["m0", "old0", "m1", "old1"]);
        assert_eq!(boot_text(&asked, &earlier, 16), "m1\nm0\nw0\nold0\nold1\n");
        assert_eq!(boot_text(&asked, &earlier, 4), "m1\nm0\nw0\nold0\n");
        assert_eq!(boot_text(&[], &earlier, 2), "m0\nold0\n");
        assert_eq!(
            keys_in_order(&boot_text(&asked, &earlier, 16)),
            keys(&["m1", "m0", "w0", "old0", "old1"])
        );
    }

    #[test]
    fn a_blob_folder_holds_entries_only_with_a_file_in_one_of_its_folders() {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "larp-tiered-test-{}-{}",
            std::process::id(),
            MADE.fetch_add(1, Relaxed)
        ));
        let entries = root.join("blobs-windows-v1-test");
        assert!(!holds_entries(&entries));
        std::fs::create_dir_all(entries.join("01")).unwrap();
        assert!(!holds_entries(&entries));
        std::fs::write(entries.join("stray"), b"not a folder").unwrap();
        assert!(!holds_entries(&entries));
        std::fs::write(
            entries.join("01").join("23456789abcdef0123456789abcdef"),
            b"VICBLOB1",
        )
        .unwrap();
        assert!(holds_entries(&entries));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nothing_is_counted_or_kept_without_a_limit() {
        let marker = "LARP_TEST_NO_BOOT_LIMIT";
        if std::env::var_os(marker).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "pipeline::tiered::tests::nothing_is_counted_or_kept_without_a_limit"])
                .env(marker, "1")
                .env_remove("LARP_PSO_BOOT_LIMIT")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        assert_eq!(limit(), None);
        note_first_ask("0123456789abcdef0123456789abcdef");
        assert!(ASKED.lock().unwrap().is_empty());
        hold_ended();
        assert_eq!(HOLD_MS.load(Relaxed), 0);
        save_soon(u64::MAX / 2);
        end();
        assert!(!CANCEL.load(Relaxed));
    }
}
