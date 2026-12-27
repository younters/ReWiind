//! A cache of decoded disc blocks with a background read-ahead thread.
//!
//! Reads go through [`ReadCache::read`] in fixed blocks of [`BLOCK`] bytes. A block that is
//! cached is copied out. A block the read-ahead thread is decoding is waited for. Any other
//! block is read by the caller itself, exactly as an uncached read would be, and kept. After
//! each read the thread decodes the next [`READ_AHEAD`] bytes of the same space with its own
//! copy of the disc, so sequential reads of a compressed or encrypted image find their blocks
//! decoded. Cached bytes are the bytes the uncached read returns, and a read that would fail
//! (out of bounds, or a block that cannot be read) takes the uncached path, so callers see the
//! same results and errors. Only host time changes.
//!
//! The cache keeps at most its byte budget, evicting the least recently used blocks. With
//! `whole` set the thread also reads every block of the main space once the read-ahead queue
//! is empty, so the whole disc ends up in memory; the caller sizes the budget to hold it.
//!
//! The cache also records which blocks the reads touch and the guest time of each first touch
//! (see [`crate::Profile`]). Given the profile of earlier runs, the thread decodes the profiled
//! blocks in first-touch order whenever the read-ahead queue is empty, up to the budget less a
//! reserve for read-ahead, and eviction takes unprofiled blocks before profiled ones.

use crate::{Profile, ProfileEntry, Result};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};

/// Bytes per cached block.
pub const BLOCK: u64 = 128 << 10;
/// Bytes decoded ahead of each read.
pub const READ_AHEAD: u64 = 4 << 20;
/// Longest read-ahead queue, in blocks. Older entries are dropped first.
const QUEUE: usize = 256;

/// The uncached reads of one copy of a disc.
pub trait SpaceReader {
    fn read_space(&mut self, space: Space, offset: u64, output: &mut [u8]) -> Result<()>;
}

/// Opens the read-ahead thread's own copy of the disc, on that thread.
pub type Opener = Box<dyn FnOnce() -> Result<Box<dyn SpaceReader>> + Send>;

/// Where a read goes: the main space ([`Disc::read`]) or a Wii partition other than the game
/// partition, by its offset on the disc.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Space {
    Main,
    Partition(u64),
    /// The whole image in the layout of a plain dump ([`crate::Disc::read_image`]) of a Wii
    /// disc. A GameCube disc's image is its main space.
    Image,
}

#[derive(Clone, Debug, Default)]
pub struct CacheOptions {
    /// Most bytes kept, at least one block.
    pub budget: u64,
    /// Read every block of the main space (or the image, with `image`) in the background.
    pub whole: bool,
    /// The reads to cache are [`crate::Disc::read_image`]'s, not the main space's. The
    /// read-ahead copy must be opened with [`crate::Disc::from_dump_source`].
    pub image: bool,
    /// Blocks earlier runs read, decoded ahead in first-touch order and kept longest.
    pub profile: Profile,
}

/// Counts for diagnostics.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub waits: u64,
    pub misses: u64,
    pub prefetched: u64,
    pub evicted: u64,
    pub bytes: u64,
    /// Profiled blocks decoded ahead.
    pub warmed: u64,
    /// Host nanoseconds readers spent waiting for blocks that were not cached yet.
    pub stall_ns: u64,
}

type Key = (Space, u64);

/// Recorded use of a block: first touch, order of first touch, reads.
type Touch = (u64, u64, u32);

struct State {
    blocks: HashMap<Key, (Arc<[u8]>, u64)>,
    /// Unprofiled blocks by last use, evicted first.
    lru: BTreeMap<u64, Key>,
    /// Profiled blocks by last use.
    hot_lru: BTreeMap<u64, Key>,
    hot: HashSet<Key>,
    tick: u64,
    bytes: u64,
    hot_bytes: u64,
    /// Profiled blocks still to decode, in first-touch order.
    warm: VecDeque<Key>,
    touched: HashMap<Key, Touch>,
    in_flight: HashSet<Key>,
    queue: VecDeque<Key>,
    queued: HashSet<Key>,
    whole_next: Option<Key>,
    stop: bool,
    stats: CacheStats,
}

struct Shared {
    state: Mutex<State>,
    /// Signals the thread: new queue entries or stop.
    work: Condvar,
    /// Signals waiting readers: a block finished (kept or failed).
    done: Condvar,
    /// Most bytes kept, which [`CacheLimit::set`] changes.
    budget: AtomicU64,
    sizes: Vec<(Space, u64)>,
    /// Guest time of the reads in progress, for the profile.
    now: AtomicU64,
}

impl Shared {
    fn budget(&self) -> u64 {
        self.budget.load(Ordering::Relaxed)
    }

    /// Bytes profiled blocks may fill; the rest is kept for read-ahead and other blocks.
    fn warm_limit(&self) -> u64 {
        let budget = self.budget();
        budget - (budget / 8).max(2 * READ_AHEAD).min(budget)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic on the thread leaves the state consistent: every change is a single step.
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn size(&self, space: Space) -> Option<u64> {
        self.sizes
            .iter()
            .find(|(candidate, _)| *candidate == space)
            .map(|(_, size)| *size)
    }

    /// Byte range of a block, clipped to its space.
    fn extent(&self, (space, index): Key) -> Option<(u64, usize)> {
        let size = self.size(space)?;
        let start = index.checked_mul(BLOCK)?;
        (start < size).then(|| (start, (size - start).min(BLOCK) as usize))
    }
}

impl State {
    fn get(&mut self, key: Key) -> Option<Arc<[u8]>> {
        let (data, tick) = self.blocks.get_mut(&key)?;
        let lru = if self.hot.contains(&key) {
            &mut self.hot_lru
        } else {
            &mut self.lru
        };
        lru.remove(tick);
        self.tick += 1;
        *tick = self.tick;
        lru.insert(self.tick, key);
        Some(data.clone())
    }

    fn insert(&mut self, key: Key, data: Arc<[u8]>, shared: &Shared) {
        if self.blocks.contains_key(&key) {
            return;
        }
        self.tick += 1;
        let size = data.len() as u64;
        self.bytes += size;
        self.blocks.insert(key, (data, self.tick));
        if self.hot.contains(&key) {
            self.hot_bytes += size;
            self.hot_lru.insert(self.tick, key);
        } else {
            self.lru.insert(self.tick, key);
        }
        self.evict(shared);
    }

    fn evict(&mut self, shared: &Shared) {
        let budget = shared.budget();
        let reserve = budget - shared.warm_limit();
        while self.bytes > budget && self.blocks.len() > 1 {
            // Unprofiled blocks go first while they hold more than their reserve.
            let cold = self.bytes - self.hot_bytes;
            let from_cold = self.hot_lru.is_empty() || cold > reserve;
            let oldest = if from_cold {
                self.lru.pop_first().or_else(|| self.hot_lru.pop_first())
            } else {
                self.hot_lru.pop_first().or_else(|| self.lru.pop_first())
            };
            let Some((_, oldest)) = oldest else {
                break;
            };
            if let Some((data, _)) = self.blocks.remove(&oldest) {
                self.bytes -= data.len() as u64;
                if self.hot.contains(&oldest) {
                    self.hot_bytes -= data.len() as u64;
                }
                self.stats.evicted += 1;
            }
        }
        self.stats.bytes = self.bytes;
    }

    fn touch(&mut self, key: Key, now: u64) {
        let order = self.touched.len() as u64;
        self.touched
            .entry(key)
            .and_modify(|(_, _, hits)| *hits = hits.saturating_add(1))
            .or_insert((now, order, 1));
    }
}

/// Removes a block from the in-flight set when its read ends, even by a panic, so no reader
/// waits for it forever.
struct Claim<'a> {
    shared: &'a Shared,
    key: Key,
}

impl Claim<'_> {
    fn finish(self, data: Option<Arc<[u8]>>) {
        let mut state = self.shared.lock();
        if let Some(data) = data {
            state.insert(self.key, data, self.shared);
        }
        drop(state);
        // Drop removes the claim and wakes the readers.
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.in_flight.remove(&self.key);
        drop(state);
        self.shared.done.notify_all();
    }
}

/// Changes how much a cache keeps while it is in use, from any thread.
pub struct CacheLimit(Weak<Shared>);

impl CacheLimit {
    /// The bytes kept now. None once the cache is gone.
    pub fn bytes(&self) -> Option<u64> {
        Some(self.0.upgrade()?.lock().bytes)
    }

    /// Keeps at most `budget` bytes from now on, but at least one block. Returns the bytes given
    /// up at once.
    pub fn set(&self, budget: u64) -> u64 {
        let Some(shared) = self.0.upgrade() else {
            return 0;
        };
        shared.budget.store(budget.max(BLOCK), Ordering::Relaxed);
        let mut state = shared.lock();
        let before = state.bytes;
        state.evict(&shared);
        let given_up = before - state.bytes;
        drop(state);
        shared.work.notify_one();
        given_up
    }
}

pub(crate) struct ReadCache {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl ReadCache {
    /// `open` runs on the read-ahead thread and returns its own copy of the disc. `sizes`
    /// gives the length of each space that reads may use; `whole` reads the first one.
    pub(crate) fn new(open: Opener, sizes: Vec<(Space, u64)>, options: CacheOptions) -> Self {
        let whole_next = sizes
            .first()
            .filter(|(_, size)| options.whole && *size > 0)
            .map(|&(space, _)| (space, 0));
        let budget = options.budget.max(BLOCK);
        let in_space = |entry: &&ProfileEntry| {
            sizes.iter().any(|&(space, size)| {
                space == entry.space && entry.block.checked_mul(BLOCK).is_some_and(|at| at < size)
            })
        };
        let warm: VecDeque<Key> = options
            .profile
            .entries()
            .iter()
            .filter(in_space)
            .map(|entry| (entry.space, entry.block))
            .collect();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                blocks: HashMap::new(),
                lru: BTreeMap::new(),
                hot_lru: BTreeMap::new(),
                hot: warm.iter().copied().collect(),
                tick: 0,
                bytes: 0,
                hot_bytes: 0,
                warm,
                touched: HashMap::new(),
                in_flight: HashSet::new(),
                queue: VecDeque::new(),
                queued: HashSet::new(),
                whole_next,
                stop: false,
                stats: CacheStats::default(),
            }),
            work: Condvar::new(),
            done: Condvar::new(),
            budget: AtomicU64::new(budget),
            sizes,
            now: AtomicU64::new(0),
        });
        let thread = shared.clone();
        let worker = std::thread::Builder::new()
            .name("alchemii-disc-read-ahead".into())
            .spawn(move || read_ahead(&thread, open))
            .ok();
        Self { shared, worker }
    }

    pub(crate) fn stats(&self) -> CacheStats {
        self.shared.lock().stats
    }

    pub(crate) fn limit(&self) -> CacheLimit {
        CacheLimit(Arc::downgrade(&self.shared))
    }

    /// Sets the guest time recorded for the reads that follow.
    pub(crate) fn set_time(&self, now: u64) {
        self.shared.now.store(now, Ordering::Relaxed);
    }

    /// The blocks read so far, in first-touch order.
    pub(crate) fn profile(&self) -> Profile {
        let state = self.shared.lock();
        let mut touched: Vec<_> = state.touched.iter().collect();
        touched.sort_by_key(|(_, (first, order, _))| (*first, *order));
        Profile::new(
            touched
                .into_iter()
                .map(|(&(space, block), &(first, _, hits))| ProfileEntry {
                    space,
                    block,
                    first,
                    hits,
                })
                .collect(),
        )
    }

    /// Reads `output.len()` bytes at `offset` of `space`. `direct` performs the uncached read
    /// on the caller's disc; it serves misses and any read the cache cannot serve.
    pub(crate) fn read(
        &self,
        space: Space,
        offset: u64,
        output: &mut [u8],
        mut direct: impl FnMut(u64, &mut [u8]) -> Result<()>,
    ) -> Result<()> {
        let len = output.len() as u64;
        let in_bounds = self
            .shared
            .size(space)
            .zip(offset.checked_add(len))
            .is_some_and(|(size, end)| end <= size);
        if len == 0 || !in_bounds {
            return direct(offset, output);
        }
        let first = offset / BLOCK;
        let last = (offset + len - 1) / BLOCK;
        {
            let now = self.shared.now.load(Ordering::Relaxed);
            let mut state = self.shared.lock();
            for index in first..=last {
                state.touch((space, index), now);
            }
        }
        for index in first..=last {
            let Some(data) = self.block((space, index), &mut direct) else {
                // Read what remains uncached so errors match an uncached read.
                let done = (index * BLOCK).saturating_sub(offset);
                return direct(offset + done, &mut output[done as usize..]);
            };
            let block_start = index * BLOCK;
            let from = offset.max(block_start);
            let to = (offset + len).min(block_start + data.len() as u64);
            output[(from - offset) as usize..(to - offset) as usize]
                .copy_from_slice(&data[(from - block_start) as usize..(to - block_start) as usize]);
        }
        self.queue_after(space, last + 1);
        Ok(())
    }

    fn block(
        &self,
        key: Key,
        direct: &mut impl FnMut(u64, &mut [u8]) -> Result<()>,
    ) -> Option<Arc<[u8]>> {
        let mut state = self.shared.lock();
        let mut waited = None;
        loop {
            if let Some(data) = state.get(key) {
                if let Some(began) = waited {
                    state.stats.waits += 1;
                    state.stats.stall_ns += elapsed_ns(began);
                } else {
                    state.stats.hits += 1;
                }
                return Some(data);
            }
            if !state.in_flight.contains(&key) {
                break;
            }
            waited.get_or_insert_with(Instant::now);
            state = self
                .shared
                .done
                .wait(state)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        state.stats.misses += 1;
        state.in_flight.insert(key);
        drop(state);
        let claim = Claim {
            shared: &self.shared,
            key,
        };
        let began = waited.unwrap_or_else(Instant::now);
        let (start, size) = self.shared.extent(key)?;
        let mut data = vec![0; size];
        let data: Option<Arc<[u8]>> = direct(start, &mut data).ok().map(|()| data.into());
        claim.finish(data.clone());
        self.shared.lock().stats.stall_ns += elapsed_ns(began);
        data
    }

    fn queue_after(&self, space: Space, next: u64) {
        let Some(size) = self.shared.size(space) else {
            return;
        };
        let end = size.div_ceil(BLOCK).min(next + READ_AHEAD / BLOCK);
        let mut state = self.shared.lock();
        let mut added = false;
        for index in next..end {
            let key = (space, index);
            if state.blocks.contains_key(&key)
                || state.in_flight.contains(&key)
                || !state.queued.insert(key)
            {
                continue;
            }
            state.queue.push_back(key);
            added = true;
            if state.queue.len() > QUEUE
                && let Some(old) = state.queue.pop_front()
            {
                state.queued.remove(&old);
            }
        }
        drop(state);
        if added {
            self.shared.work.notify_one();
        }
    }
}

impl Drop for ReadCache {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.work.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn elapsed_ns(began: Instant) -> u64 {
    u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn read_ahead(shared: &Shared, open: Opener) {
    let Ok(mut disc) = open() else {
        return;
    };
    loop {
        let mut state = shared.lock();
        let (key, warming) = loop {
            if state.stop {
                return;
            }
            if let Some(key) = state.queue.pop_front() {
                state.queued.remove(&key);
                break (key, false);
            }
            // Once profiled blocks fill their share, the rest waits for the game or a new limit.
            if state.hot_bytes + BLOCK <= shared.warm_limit()
                && let Some(key) = state.warm.pop_front()
            {
                break (key, true);
            }
            if let Some((space, index)) = state.whole_next {
                let next = (space, index + 1);
                state.whole_next = shared.extent(next).map(|_| next);
                break ((space, index), false);
            }
            state = shared
                .work
                .wait(state)
                .unwrap_or_else(|poison| poison.into_inner());
        };
        if state.blocks.contains_key(&key) || !state.in_flight.insert(key) {
            continue;
        }
        drop(state);
        let claim = Claim { shared, key };
        let Some((start, size)) = shared.extent(key) else {
            continue;
        };
        let mut data = vec![0; size];
        let data = disc
            .read_space(key.0, start, &mut data)
            .ok()
            .map(|()| Arc::<[u8]>::from(data));
        if data.is_some() {
            let mut state = shared.lock();
            state.stats.prefetched += 1;
            state.stats.warmed += u64::from(warming);
        }
        claim.finish(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    struct Bytes(Arc<Vec<u8>>);

    impl SpaceReader for Bytes {
        fn read_space(&mut self, space: Space, offset: u64, output: &mut [u8]) -> Result<()> {
            assert_eq!(space, Space::Main);
            crate::read_slice(&self.0, offset, output)
        }
    }

    fn image(size: usize) -> Arc<Vec<u8>> {
        Arc::new((0..size).map(|i| (i * 7 + i / 4096) as u8).collect())
    }

    fn cache(bytes: &Arc<Vec<u8>>, budget: u64, whole: bool) -> ReadCache {
        profiled(bytes, budget, whole, Profile::default())
    }

    fn profiled(bytes: &Arc<Vec<u8>>, budget: u64, whole: bool, profile: Profile) -> ReadCache {
        let copy = bytes.clone();
        ReadCache::new(
            Box::new(move || Ok(Box::new(Bytes(copy)) as Box<dyn SpaceReader>)),
            vec![(Space::Main, bytes.len() as u64)],
            CacheOptions {
                budget,
                whole,
                image: false,
                profile,
            },
        )
    }

    fn wait_for(mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn cached_reads_match_uncached_reads() {
        let bytes = image((3 << 20) + 77);
        let len = bytes.len() as u64;
        for whole in [false, true] {
            for budget in [BLOCK, 8 << 20] {
                let cache = cache(&bytes, budget, whole);
                let mut plain = Bytes(bytes.clone());
                let mut state = 1u64;
                for _ in 0..400 {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    let offset = (state >> 20) % (len + 4096);
                    let size = ((state >> 8) % (300 << 10)) as usize;
                    let mut expected = vec![0; size];
                    let want = plain.read_space(Space::Main, offset, &mut expected);
                    let mut got = vec![0; size];
                    let have = cache.read(Space::Main, offset, &mut got, |o, out| {
                        plain.read_space(Space::Main, o, out)
                    });
                    match (&want, &have) {
                        (Ok(()), Ok(())) => assert_eq!(expected, got, "{offset:#x} {size:#x}"),
                        (Err(want), Err(have)) => assert_eq!(want.to_string(), have.to_string()),
                        _ => panic!("{offset:#x} {size:#x}: {want:?} != {have:?}"),
                    }
                }
                assert!(cache.stats().bytes <= budget);
            }
        }
    }

    #[test]
    fn read_ahead_fills_following_blocks() {
        let bytes = image(2 << 20);
        let cache = cache(&bytes, 64 << 20, false);
        let mut plain = Bytes(bytes.clone());
        let mut out = vec![0; 0x8000];
        cache
            .read(Space::Main, 0, &mut out, |o, b| {
                plain.read_space(Space::Main, o, b)
            })
            .unwrap();
        wait_for(|| cache.stats().prefetched >= 15);
        assert_eq!(cache.stats().prefetched, 15);
        for offset in (0x8000..bytes.len() as u64).step_by(0x8000) {
            cache
                .read(Space::Main, offset, &mut out, |_, _| {
                    panic!("block at {offset:#x} was not read ahead")
                })
                .unwrap();
            assert_eq!(out, bytes[offset as usize..][..0x8000]);
        }
    }

    #[test]
    fn whole_disc_reads_every_block() {
        let bytes = image((1 << 20) + 1234);
        let len = bytes.len() as u64;
        let cache = cache(&bytes, len, true);
        wait_for(|| cache.stats().bytes >= len);
        let mut out = vec![0; bytes.len()];
        cache
            .read(Space::Main, 0, &mut out, |_, _| panic!("not cached"))
            .unwrap();
        assert_eq!(out, bytes[..]);
    }

    #[test]
    fn records_first_touch_order_and_hits() {
        let bytes = image(4 << 20);
        let cache = cache(&bytes, 64 << 20, false);
        let mut plain = Bytes(bytes.clone());
        let mut out = vec![0; 16];
        for (time, block) in [(10, 20), (20, 3), (30, 20), (40, 7)] {
            cache.set_time(time);
            cache
                .read(Space::Main, block * BLOCK, &mut out, |o, b| {
                    plain.read_space(Space::Main, o, b)
                })
                .unwrap();
        }
        let order: Vec<_> = cache
            .profile()
            .entries()
            .iter()
            .map(|entry| (entry.block, entry.first, entry.hits))
            .collect();
        assert_eq!(order, [(20, 10, 2), (3, 20, 1), (7, 40, 1)]);
    }

    #[test]
    fn warm_up_decodes_profiled_blocks_and_keeps_them() {
        let bytes = image(8 << 20);
        let entries = [40u64, 2, 33]
            .iter()
            .enumerate()
            .map(|(time, &block)| ProfileEntry {
                space: Space::Main,
                block,
                first: time as u64,
                hits: 1,
            })
            .collect();
        // Room for the three profiled blocks plus the read-ahead reserve.
        let budget = 3 * BLOCK + 2 * READ_AHEAD;
        let cache = profiled(&bytes, budget, false, Profile::new(entries));
        wait_for(|| cache.stats().warmed >= 3);
        assert_eq!(cache.stats().warmed, 3);
        let mut plain = Bytes(bytes.clone());
        let mut out = vec![0; 64];
        // Unprofiled reads and their read-ahead overflow the budget: profiled blocks stay.
        for block in 48..64 {
            cache
                .read(Space::Main, block * BLOCK, &mut out, |o, b| {
                    plain.read_space(Space::Main, o, b)
                })
                .unwrap();
        }
        for block in [40u64, 2, 33] {
            cache
                .read(Space::Main, block * BLOCK + 5, &mut out, |_, _| {
                    panic!("profiled block {block} was not kept")
                })
                .unwrap();
            assert_eq!(out, bytes[(block * BLOCK + 5) as usize..][..64]);
        }
        assert!(cache.stats().bytes <= budget);
    }

    #[test]
    fn a_new_limit_gives_blocks_up_at_once_and_warms_the_rest_when_it_grows() {
        let bytes = image(32 << 20);
        let entries = (0..200)
            .map(|block| ProfileEntry {
                space: Space::Main,
                block,
                first: block,
                hits: 1,
            })
            .collect();
        let few = 20 * BLOCK + 2 * READ_AHEAD;
        let cache = profiled(&bytes, few, false, Profile::new(entries));
        let limit = cache.limit();
        wait_for(|| cache.stats().warmed >= 20);
        limit.set(64 << 20);
        wait_for(|| cache.stats().warmed >= 200);
        assert_eq!(limit.bytes(), Some(200 * BLOCK));
        assert_eq!(limit.set(few), 200 * BLOCK - few);
        assert_eq!(limit.bytes(), Some(few));
        // What it gave up is read again.
        let mut plain = Bytes(bytes.clone());
        let mut out = vec![0; 200 * BLOCK as usize];
        cache
            .read(Space::Main, 0, &mut out, |o, b| {
                plain.read_space(Space::Main, o, b)
            })
            .unwrap();
        assert_eq!(out, bytes[..out.len()]);
        assert!(cache.stats().bytes <= few);
        drop(cache);
        assert_eq!((limit.bytes(), limit.set(few)), (None, 0));
    }
}
