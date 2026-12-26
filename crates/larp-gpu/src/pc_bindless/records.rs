use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError, Weak};

const CLASS_DWORDS: u32 = larp_shader_abi::pc::PC_CBV_ALIGNMENT_BYTES / 4;
const LIST_DWORDS: u32 = 4096;

#[cfg(test)]
thread_local! {
    pub(crate) static LIVE_READS: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[derive(Default)]
struct Space {
    /// Coalesced, disjoint, non-empty free intervals: `start_dword -> len_dwords`.
    free: BTreeMap<u32, u32>,
    /// Secondary size index `(len_dwords, start_dword)` for fast best-fit lookup.
    by_size: BTreeSet<(u32, u32)>,
    end: u32,
    high_water: u32,
    live: u32,
}

impl Space {
    fn insert_free(&mut self, start: u32, len: u32) {
        self.free.insert(start, len);
        self.by_size.insert((len, start));
    }

    fn remove_free(&mut self, start: u32, len: u32) {
        let removed = self.free.remove(&start);
        debug_assert_eq!(removed, Some(len));
        let removed_idx = self.by_size.remove(&(len, start));
        debug_assert!(removed_idx);
    }

    fn alloc(&mut self, dwords: u32, most: u32) -> Option<u32> {
        let found = self
            .by_size
            .range((dwords, 0)..)
            .copied()
            .find(|&(_, start)| start.checked_add(dwords).is_some_and(|end| end <= most));
        let dword = if let Some((avail, start)) = found {
            self.remove_free(start, avail);
            if avail > dwords {
                self.insert_free(start + dwords, avail - dwords);
            }
            start
        } else {
            let dword = self.end;
            let end = dword.checked_add(dwords).filter(|&end| end <= most)?;
            self.end = end;
            self.high_water = self.high_water.max(end);
            dword
        };
        self.live += dwords;
        Some(dword)
    }

    fn release(&mut self, mut start: u32, released: u32) {
        let mut len = released;
        if let Some((&prev_start, &prev_len)) = self.free.range(..start).next_back()
            && prev_start.checked_add(prev_len) == Some(start)
        {
            self.remove_free(prev_start, prev_len);
            start = prev_start;
            len += prev_len;
        }
        if let Some(end) = start.checked_add(len)
            && let Some(&next_len) = self.free.get(&end)
        {
            self.remove_free(end, next_len);
            len += next_len;
        }
        if start.checked_add(len) == Some(self.end) {
            self.end = start.max(CLASS_DWORDS);
        } else {
            self.insert_free(start, len);
        }
        self.live -= released;
    }
}

/// The backing buffer for immutable b6 records. A record keeps
/// its DWORDs until its last owner drops it, so whatever command list reads one must own it until it has run.
pub struct PcMaterialRecords {
    card: *mut u32,
    gpu: u64,
    dwords: u32,
    space: Mutex<Space>,
    refused: AtomicU64,
    _memory: Box<dyn Any + Send + Sync>,
}

unsafe impl Send for PcMaterialRecords {}
unsafe impl Sync for PcMaterialRecords {}

impl PcMaterialRecords {
    /// Records in the `dwords` DWORDs at `card`, which `memory` keeps mapped.
    ///
    /// # Safety
    /// `card` is valid for writes of `dwords` DWORDs while `memory` lives, and nothing else writes them.
    pub unsafe fn over(card: *mut u32, dwords: u32, memory: Box<dyn Any + Send + Sync>) -> Arc<Self> {
        unsafe { Self::over_card(card, 0, dwords, memory) }
    }

    pub(crate) unsafe fn over_card(
        card: *mut u32, gpu: u64, dwords: u32, memory: Box<dyn Any + Send + Sync>,
    ) -> Arc<Self> {
        let space = Mutex::new(Space { end: CLASS_DWORDS, high_water: CLASS_DWORDS, ..Space::default() });
        Arc::new(Self { card, gpu, dwords, space, refused: AtomicU64::new(0), _memory: memory })
    }

    pub(crate) fn dword_of(&self, gpu: u64) -> Option<u32> {
        let past = gpu.checked_sub(self.gpu).filter(|past| self.gpu != 0 && past.is_multiple_of(4))? / 4;
        u32::try_from(past).ok().filter(|dword| *dword < self.dwords)
    }

    fn space(&self) -> MutexGuard<'_, Space> {
        self.space.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn class_of(len: usize) -> (usize, u32) {
        let class = len.div_ceil(CLASS_DWORDS as usize).max(1);
        (class, class as u32 * CLASS_DWORDS)
    }

    fn room(self: &Arc<Self>, len: usize) -> Option<Arc<RecordRoom>> {
        self.room_within(len, self.dwords)
    }

    fn room_within(self: &Arc<Self>, len: usize, most: u32) -> Option<Arc<RecordRoom>> {
        let room = self.free_room(len, most);
        if room.is_none() {
            self.refuse(len, most);
        }
        room
    }

    #[cold]
    fn refuse(&self, len: usize, most: u32) {
        static TOLD: Once = Once::new();
        self.refused.fetch_add(1, Ordering::Relaxed);
        TOLD.call_once(|| {
            let (high_water, live) = self.usage_bytes();
            tracing::warn!(
                asked_bytes = len * 4,
                share_mib = to_mib(u64::from(most) * 4),
                pc_records_live_mib = to_mib(live),
                pc_records_peak_mib = to_mib(high_water),
                pc_records_cap_mib = to_mib(self.capacity_bytes()),
                "pc material records: no room left, larger with LARP_PC_RECORD_MIB (later refusals are only counted)"
            );
        });
    }

    fn free_room(self: &Arc<Self>, len: usize, most: u32) -> Option<Arc<RecordRoom>> {
        let (_, dwords) = Self::class_of(len);
        let dword = self.space().alloc(dwords, most)?;
        Some(Arc::new(RecordRoom { records: Arc::clone(self), dword, dwords }))
    }

    pub(crate) fn reserve_list(self: &Arc<Self>, dwords: u32) -> Option<(Arc<RecordRoom>, super::emit::EmitPage)> {
        let room = self.room_within(dwords as usize, self.dwords / 4 * 3)?;
        let card = std::ptr::NonNull::new(self.card)?;
        let page = unsafe { super::emit::EmitPage::over(card, self.gpu, room.dword, room.dwords) };
        Some((room, page))
    }

    /// Writes `words` as a new record; `None` when the buffer has no room for it.
    pub fn publish(self: &Arc<Self>, words: Box<[u32]>) -> Option<Arc<PcMaterialRecord>> {
        let room = self.room(words.len())?;
        Some(room.write(room.dword, words))
    }

    pub(crate) fn live_words_at(&self, dword: u32, len: usize) -> Box<[u32]> {
        assert!(u64::from(dword) + len as u64 <= u64::from(self.dwords));
        #[cfg(test)]
        LIVE_READS.with_borrow_mut(|read| read.push(dword));
        (0..len).map(|at| unsafe { self.card.add(dword as usize + at).read_volatile() }).collect()
    }

    /// DWORDs set aside for live records: their padding and the rest of the rooms they lie in included.
    pub fn live_dwords(&self) -> u32 {
        self.space().live
    }

    pub(crate) fn dwords(&self) -> u32 {
        self.dwords
    }

    pub(crate) fn capacity_bytes(&self) -> u64 {
        u64::from(self.dwords) * 4
    }

    pub fn usage_bytes(&self) -> (u64, u64) {
        let space = self.space();
        (u64::from(space.high_water) * 4, u64::from(space.live) * 4)
    }

    #[cfg(all(test, feature = "runtime-shader-compiler"))]
    pub(crate) fn test_flip(&self, dword: u32) {
        assert!(dword < self.dwords);
        let at = unsafe { self.card.add(dword as usize) };
        unsafe { at.write_volatile(!at.read_volatile()) };
    }

    #[cfg(test)]
    pub(crate) fn hold_space(&self) -> impl Sized + '_ {
        self.space()
    }
}

impl fmt::Debug for PcMaterialRecords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcMaterialRecords").field("dwords", &self.dwords).field("live", &self.live_dwords()).finish()
    }
}

static ON_CARD: Mutex<Vec<Weak<PcMaterialRecords>>> = Mutex::new(Vec::new());

pub(crate) fn watch_usage(records: &Arc<PcMaterialRecords>) {
    let mut on_card = ON_CARD.lock().unwrap_or_else(PoisonError::into_inner);
    on_card.retain(|known| known.strong_count() != 0);
    on_card.push(Arc::downgrade(records));
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VramSnapshot {
    pub live: u64,
    pub peak: u64,
    pub cap: u64,
    pub refused: u64,
}

impl VramSnapshot {
    fn of<'a>(buffers: impl IntoIterator<Item = &'a Arc<PcMaterialRecords>>) -> Self {
        buffers.into_iter().fold(Self::default(), |sum, records| {
            let (high_water, live) = records.usage_bytes();
            Self {
                live: sum.live + live,
                peak: sum.peak + high_water,
                cap: sum.cap + records.capacity_bytes(),
                refused: sum.refused + records.refused.load(Ordering::Relaxed),
            }
        })
    }
}

impl fmt::Display for VramSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f, "pc_records_live_mib={:.3} pc_records_peak_mib={:.3} pc_records_cap_mib={:.3} pc_records_refused={}",
            to_mib(self.live), to_mib(self.peak), to_mib(self.cap), self.refused,
        )
    }
}

fn to_mib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1 << 20)
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    let alive: Vec<_> =
        ON_CARD.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(Weak::upgrade).collect();
    VramSnapshot::of(&alive)
}

pub(crate) fn report_exit() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| tracing::info!("pc material records at exit: {}", vram_snapshot()));
}

/// DWORDs of the buffer set aside for one record or for one list's, given back when their last owner drops them.
pub struct RecordRoom {
    records: Arc<PcMaterialRecords>,
    dword: u32,
    dwords: u32,
}

impl RecordRoom {
    pub(crate) fn contains(&self, dword: u32, len: u32) -> bool {
        dword >= self.dword && u64::from(dword) + u64::from(len) <= u64::from(self.dword) + u64::from(self.dwords)
    }

    fn fill(&self, dword: u32, words: &[u32]) {
        assert!(u32::try_from(words.len()).is_ok_and(|len| self.contains(dword, len)));
        let (_, span) = PcMaterialRecords::class_of(words.len());
        assert!(self.contains(dword, span));
        for (at, &word) in words.iter().enumerate() {
            unsafe { self.records.card.add(dword as usize + at).write_volatile(word) };
        }
        for at in words.len()..span as usize {
            unsafe { self.records.card.add(dword as usize + at).write_volatile(0) };
        }
    }

    fn write(self: &Arc<Self>, dword: u32, words: Box<[u32]>) -> Arc<PcMaterialRecord> {
        self.fill(dword, &words);
        Arc::new(PcMaterialRecord { _room: Arc::clone(self), dword, words })
    }
}

impl Drop for RecordRoom {
    fn drop(&mut self) {
        self.records.space().release(self.dword, self.dwords);
    }
}

/// The records one command list makes for its own draws, laid end to end in rooms only that list fills, so recording
/// threads meet at the buffer's lock once a room and not once a record.
#[derive(Default)]
pub struct PcListRecords {
    room: Option<Arc<RecordRoom>>,
    next: u32,
}

impl PcListRecords {
    /// The first DWORD of `words` written into the list's room. `own` gets each room the list starts and must keep it
    /// until the list has run.
    pub fn publish_slice(
        &mut self,
        records: &Arc<PcMaterialRecords>,
        words: &[u32],
        own: impl FnOnce(Arc<RecordRoom>),
    ) -> Option<u32> {
        let mut apart = None;
        let (room, dword) = self.place(records, words.len(), own, &mut apart)?;
        room.fill(dword, words);
        Some(dword)
    }

    fn place<'a>(
        &'a mut self,
        records: &Arc<PcMaterialRecords>,
        len: usize,
        own: impl FnOnce(Arc<RecordRoom>),
        apart: &'a mut Option<Arc<RecordRoom>>,
    ) -> Option<(&'a Arc<RecordRoom>, u32)> {
        let (_, dwords) = PcMaterialRecords::class_of(len);
        if !self.room.as_ref().is_some_and(|room| self.next + dwords <= room.dword + room.dwords) {
            let shared = (dwords <= LIST_DWORDS).then(|| records.room(LIST_DWORDS as usize)).flatten();
            let Some(room) = shared else {
                let room = apart.insert(records.room(len)?);
                own(Arc::clone(room));
                return Some((room, room.dword));
            };
            own(Arc::clone(&room));
            self.next = room.dword;
            self.room = Some(room);
        }
        let dword = self.next;
        self.next += dwords;
        Some((self.room.as_ref()?, dword))
    }
}

/// One immutable record of [`PcMaterialRecords`].
pub struct PcMaterialRecord {
    _room: Arc<RecordRoom>,
    dword: u32,
    words: Box<[u32]>,
}

impl PcMaterialRecord {
    /// The record offset in DWORDs from the start of the backing buffer.
    pub fn material_id(&self) -> u32 {
        self.dword
    }

    pub fn words(&self) -> &[u32] {
        &self.words
    }
}

impl PartialEq for PcMaterialRecord {
    fn eq(&self, other: &Self) -> bool {
        self.dword == other.dword && self.words == other.words
    }
}

impl Eq for PcMaterialRecord {}

impl fmt::Debug for PcMaterialRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcMaterialRecord").field("dword", &self.dword).field("words", &self.words).finish()
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    fn buffer(dwords: u32) -> Arc<PcMaterialRecords> {
        let mut memory = vec![0u32; dwords as usize];
        unsafe { PcMaterialRecords::over(memory.as_mut_ptr(), dwords, Box::new(memory)) }
    }

    #[test]
    fn usage_is_the_high_water_mark_and_what_is_live() {
        let records = buffer(8 * CLASS_DWORDS);
        let class = u64::from(CLASS_DWORDS) * 4;
        assert_eq!((records.usage_bytes(), records.capacity_bytes()), ((class, 0), 8 * class));
        let one = records.publish(Box::new([1])).unwrap();
        let two = records.publish(vec![2; CLASS_DWORDS as usize + 1].into()).unwrap();
        assert_eq!(records.usage_bytes(), (4 * class, 3 * class));
        drop(two);
        assert_eq!(records.usage_bytes(), (4 * class, class), "the high water mark stays");
        drop(one);
        assert_eq!(records.usage_bytes(), (4 * class, 0));
        let again = records.publish(Box::new([3])).unwrap();
        assert_eq!(records.usage_bytes(), (4 * class, class), "a room given back is used first");
        drop(again);
    }

    #[test]
    fn every_refusal_of_a_full_buffer_is_counted_and_shown() {
        let (small, large) = (buffer(3 * CLASS_DWORDS), buffer(1 << 18));
        let held: Vec<_> = (0..2).map(|at| small.publish(Box::new([at])).unwrap()).collect();
        assert_eq!(VramSnapshot::of([&small]).refused, 0);
        assert!(small.publish(Box::new([9])).is_none());
        assert!(small.reserve_list(CLASS_DWORDS).is_none());
        let mut list = PcListRecords::default();
        assert_eq!(list.publish_slice(&small, &[1], |_| {}), None);
        let class = u64::from(CLASS_DWORDS) * 4;
        let shown = VramSnapshot::of([&small, &large]);
        assert_eq!(shown, VramSnapshot { live: 2 * class, peak: 4 * class, cap: 3 * class + (1 << 20), refused: 4 });
        drop(held);
        assert!(small.publish(Box::new([9])).is_some());
        assert_eq!(VramSnapshot::of([&small]).refused, 4);
        let line = VramSnapshot { live: 3 << 19, peak: 2 << 20, cap: 64 << 20, refused: 4 }.to_string();
        assert_eq!(line, "pc_records_live_mib=1.500 pc_records_peak_mib=2.000 pc_records_cap_mib=64.000 pc_records_refused=4");
    }

    #[test]
    fn coalesced_smaller_rooms_satisfy_large_list_page_without_refusal() {
        const CAP_DWORDS: u32 = 1 << 25; // 128 MiB
        const PAGE_LARGE: u32 = 1 << 18; // 1 MiB
        const LIST_ROOM: usize = LIST_DWORDS as usize; // 16 KiB

        let records = buffer(CAP_DWORDS);
        let share_dwords = CAP_DWORDS / 4 * 3;
        // Fill almost the entire 96 MiB share with 16 KiB rooms.
        let mut rooms = Vec::new();
        while records.live_dwords() + LIST_DWORDS <= share_dwords - CLASS_DWORDS {
            rooms.push(records.room(LIST_ROOM).expect("fits within 96 MiB share"));
        }
        assert!(records.reserve_list(PAGE_LARGE).is_none(), "share is full");
        let refusals_before = VramSnapshot::of([&records]).refused;
        assert_eq!(refusals_before, 1);

        // Drop a contiguous run of 64 smaller rooms (1 MiB total) in the middle of the buffer.
        // Without coalescing, the subsequent 1 MiB reserve_list fails permanently even with live < share.
        let middle = rooms.len() / 2;
        rooms.drain(middle..middle + 64);
        assert!(records.live_dwords() + PAGE_LARGE <= share_dwords);

        let (page_room, page) = records.reserve_list(PAGE_LARGE).expect("coalesced smaller rooms satisfy 1 MiB page");
        assert_eq!(page.left(), PAGE_LARGE);
        assert_eq!(VramSnapshot::of([&records]).refused, refusals_before, "no additional refusal");
        drop((page_room, rooms));
        assert_eq!(records.live_dwords(), 0);
    }

    #[test]
    fn splitting_a_larger_free_interval_returns_the_remainder_and_tail_shrink_keeps_high_water() {
        let records = buffer(16 * CLASS_DWORDS);
        let class = u64::from(CLASS_DWORDS) * 4;
        let a = records.publish(vec![1; 4 * CLASS_DWORDS as usize].into()).unwrap();
        let b = records.publish(vec![2; CLASS_DWORDS as usize].into()).unwrap();
        assert_eq!(records.usage_bytes(), (6 * class, 5 * class));

        // Free `a` (4 classes) while `b` pins the tail; `a` stays in the free map.
        drop(a);
        assert_eq!(records.usage_bytes(), (6 * class, class));

        // Allocate 1 class: splits `a` into [CLASS, 2*CLASS) live and [2*CLASS, 5*CLASS) free (3 classes).
        let s1 = records.publish(vec![3; CLASS_DWORDS as usize].into()).unwrap();
        let s2 = records.publish(vec![4; 3 * CLASS_DWORDS as usize].into()).unwrap();
        assert_eq!(s1.material_id(), CLASS_DWORDS);
        assert_eq!(s2.material_id(), 2 * CLASS_DWORDS);
        assert_eq!(records.usage_bytes(), (6 * class, 5 * class));

        // Dropping everything shrinks `space.end` back to CLASS_DWORDS while preserving high_water.
        drop((s1, s2, b));
        assert_eq!(records.usage_bytes(), (6 * class, 0));
        let space = records.space();
        assert_eq!(space.end, CLASS_DWORDS);
        assert_eq!(space.high_water, 6 * CLASS_DWORDS);
        assert!(space.free.is_empty());
        assert!(space.by_size.is_empty());
    }
}
