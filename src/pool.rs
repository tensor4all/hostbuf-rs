use super::{array, Block, Buffer, Error, Lease, Owner, UninitBuffer};
use std::{
    alloc::Layout,
    marker::PhantomData,
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc, Mutex, MutexGuard,
    },
};

/// Snapshot of idle storage and cumulative activity since pool creation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    idle_count: usize,
    idle_bytes: usize,
    hits: u64,
    misses: u64,
    limit_evictions: u64,
    clears: u64,
}
impl Stats {
    /// Number of idle blocks.
    pub fn idle_count(&self) -> usize {
        self.idle_count
    }
    /// Total original allocation sizes of idle blocks.
    pub fn idle_bytes(&self) -> usize {
        self.idle_bytes
    }
    /// Nonempty lookups that reused a block.
    pub fn hits(&self) -> u64 {
        self.hits
    }
    /// Nonempty lookups with no eligible block, including failed allocations.
    pub fn misses(&self) -> u64 {
        self.misses
    }
    /// Blocks discarded because of the cap, including rejected returns.
    pub fn limit_evictions(&self) -> u64 {
        self.limit_evictions
    }
    /// Number of explicit clear calls (including when already empty).
    pub fn clears(&self) -> u64 {
        self.clears
    }
}

/// Caller-owned cache of reusable global host allocations.
/// Dropping it closes the cache without invalidating checked-out buffers.
pub struct Pool {
    state: Arc<State>,
}
pub(super) struct State {
    limit: AtomicUsize,
    idle: Mutex<Idle>,
}
#[derive(Default)]
struct Idle {
    blocks: Vec<Block>,
    stats: Stats,
    closed: bool,
}

impl Idle {
    fn remove(&mut self, at: usize) -> Block {
        let block = self.blocks.remove(at);
        self.stats.idle_count -= 1;
        self.stats.idle_bytes -= block.layout.size();
        block
    }
    fn evict(&mut self) -> Block {
        self.stats.limit_evictions = self.stats.limit_evictions.saturating_add(1);
        self.remove(0)
    }
    fn drain(&mut self) -> Vec<Block> {
        self.stats.idle_count = 0;
        self.stats.idle_bytes = 0;
        std::mem::take(&mut self.blocks)
    }
}
fn key(layout: Layout) -> (usize, usize) {
    (layout.size(), layout.align())
}
impl State {
    fn lock(&self) -> MutexGuard<'_, Idle> {
        self.idle.lock().expect("pool bookkeeping mutex poisoned")
    }

    pub(super) fn put(&self, block: Block) {
        let size = block.layout.size();
        let mut spare = Vec::new();
        loop {
            let mut idle = self.lock();
            let limit = self.limit.load(Relaxed);
            if idle.closed {
                return;
            }
            if size > limit {
                idle.stats.limit_evictions = idle.stats.limit_evictions.saturating_add(1);
                return;
            }
            if idle.stats.idle_bytes > limit - size {
                if key(block.layout) < key(idle.blocks[0].layout) {
                    idle.stats.limit_evictions = idle.stats.limit_evictions.saturating_add(1);
                    return;
                }
                let victim = idle.evict();
                drop(idle);
                drop(victim);
                continue;
            }
            if idle.blocks.len() == idle.blocks.capacity() {
                if spare.capacity() <= idle.blocks.len() {
                    let needed = idle.blocks.len() + 1;
                    drop(idle);
                    // Best-effort retention; the payload is released on metadata OOM.
                    if spare.try_reserve(needed).is_err() {
                        return;
                    }
                    continue;
                }
                spare.append(&mut idle.blocks);
                std::mem::swap(&mut spare, &mut idle.blocks);
            }
            let at = idle
                .blocks
                .partition_point(|b| key(b.layout) < key(block.layout));
            idle.blocks.insert(at, block);
            idle.stats.idle_count += 1;
            idle.stats.idle_bytes += size;
            return;
        }
    }

    fn take(
        &self,
        request: Layout,
        eligible: impl Fn(&Block) -> bool,
    ) -> Result<(Block, bool), Error> {
        debug_assert_ne!(request.size(), 0);
        {
            let mut idle = self.lock();
            if request.size() > self.limit.load(Relaxed) {
                return Err(Error::LimitExceeded);
            }
            let start = idle
                .blocks
                .partition_point(|b| b.layout.size() < request.size());
            if let Some(offset) = idle.blocks[start..].iter().position(eligible) {
                idle.stats.hits = idle.stats.hits.saturating_add(1);
                return Ok((idle.remove(start + offset), true));
            }
            idle.stats.misses = idle.stats.misses.saturating_add(1);
        }
        Ok((Block::new(request)?, false))
    }
}

impl Pool {
    /// Create a pool with the given maximum request and idle-storage bytes.
    pub fn new(byte_limit: usize) -> Self {
        Self {
            state: Arc::new(State {
                limit: AtomicUsize::new(byte_limit),
                idle: Mutex::new(Idle::default()),
            }),
        }
    }
    /// Read the byte limit without taking the bookkeeping lock.
    pub fn byte_limit(&self) -> usize {
        self.state.limit.load(Relaxed)
    }
    /// Change the limit and trim idle blocks from smallest to largest.
    /// Concurrent operations may observe the new limit while trimming is in progress.
    pub fn set_byte_limit(&self, byte_limit: usize) {
        let mut idle = self.state.lock();
        self.state.limit.store(byte_limit, Relaxed);
        while idle.stats.idle_bytes > self.byte_limit() {
            let victim = idle.evict();
            drop(idle);
            drop(victim);
            idle = self.state.lock();
        }
    }
    /// Release all currently idle blocks. Outstanding leases may still return.
    pub fn clear(&self) {
        let blocks = {
            let mut idle = self.state.lock();
            idle.stats.clears = idle.stats.clears.saturating_add(1);
            idle.drain()
        };
        drop(blocks);
    }
    /// Take a consistent snapshot of counters and idle storage.
    pub fn stats(&self) -> Stats {
        self.state.lock().stats
    }

    /// Check out storage without reading or initializing it.
    pub fn acquire_uninit<T: Copy + 'static>(&self, len: usize) -> Result<UninitBuffer<T>, Error> {
        self.acquire_uninit_with_retention(len, true)
    }
    /// Like [`Self::acquire_uninit`], but `retain_single = false` skips
    /// retention for a fresh one-element allocation. Reused allocations return as usual.
    pub fn acquire_uninit_with_retention<T: Copy + 'static>(
        &self,
        len: usize,
        retain_single: bool,
    ) -> Result<UninitBuffer<T>, Error> {
        let layout = array::<T>(len)?;
        let (block, reuse) = if len == 0 {
            (None, false)
        } else {
            let (block, reuse) = self
                .state
                .take(layout, |b| b.layout.align() >= layout.align())?;
            (Some(block), reuse)
        };
        Ok(UninitBuffer {
            lease: Lease {
                block,
                state: Arc::clone(&self.state),
                retain: retain_single || len != 1 || reuse,
            },
            len,
            element: PhantomData,
        })
    }
    /// Check out an initialized fixed-length buffer.
    pub fn acquire_filled<T: Copy + 'static>(
        &self,
        len: usize,
        value: T,
    ) -> Result<Buffer<T>, Error> {
        self.acquire_filled_with_retention(len, value, true)
    }
    /// Like [`Self::acquire_filled`] with the policy of [`Self::acquire_uninit_with_retention`].
    pub fn acquire_filled_with_retention<T: Copy + 'static>(
        &self,
        len: usize,
        value: T,
        retain_single: bool,
    ) -> Result<Buffer<T>, Error> {
        let mut raw = self.acquire_uninit_with_retention(len, retain_single)?;
        raw.as_mut_slice().fill(std::mem::MaybeUninit::new(value));
        // SAFETY: fill wrote valid T values to the entire requested prefix.
        Ok(unsafe { raw.assume_init() })
    }
    /// Check out an empty, growable Vec with at least `min_capacity` elements
    /// of capacity. Its memory only returns via explicit donation.
    pub fn acquire_vec<T: Copy + 'static>(&self, min_capacity: usize) -> Result<Vec<T>, Error> {
        let request = array::<T>(min_capacity)?;
        if min_capacity == 0 {
            return Ok(Vec::new());
        }
        let (block, _) = self.state.take(request, |b| b.capacity::<T>().is_some())?;
        let capacity = block.capacity::<T>().expect("exact Vec layout");
        // SAFETY: exact global layout and length zero requires no initialization.
        Ok(unsafe { block.into_vec(0, capacity) })
    }
    /// Check out a growable Vec whose first `len` elements are set to `value`.
    pub fn acquire_vec_filled<T: Copy + 'static>(
        &self,
        len: usize,
        value: T,
    ) -> Result<Vec<T>, Error> {
        let mut vec = self.acquire_vec(len)?;
        for _ in 0..len {
            vec.push(value);
        }
        Ok(vec)
    }
    /// Donate a Vec's allocation; zero-capacity and ZST inputs are discarded.
    pub fn donate<T: Copy + 'static>(&self, vec: Vec<T>) {
        self.donate_with_retention(vec, true);
    }
    /// Like [`Self::donate`], but `retain_single = false` discards capacity-one Vecs.
    pub fn donate_with_retention<T: Copy + 'static>(&self, vec: Vec<T>, retain_single: bool) {
        if !retain_single && vec.capacity() == 1 {
            return;
        }
        if let Some(block) = Block::from_vec(vec) {
            self.state.put(block);
        }
    }
    /// Donate a Global allocation, or release a Pool/Foreign owner normally.
    /// No data is copied and no allocation changes its original return state.
    pub fn reclaim<T: Copy + 'static>(&self, buffer: Buffer<T>) {
        if let Owner::Global(vec) = buffer.owner {
            self.donate(vec);
        }
    }
    /// Donate a Global allocation under the caller's retention policy, or
    /// release a Pool/Foreign owner normally. No data is copied and no
    /// allocation changes its original return state. `retain_single = false`
    /// discards capacity-one Global allocations only (it does not look at the
    /// initialized length).
    pub fn reclaim_with_retention<T: Copy + 'static>(
        &self,
        buffer: Buffer<T>,
        retain_single: bool,
    ) {
        if let Owner::Global(vec) = buffer.owner {
            self.donate_with_retention(vec, retain_single);
        }
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        let blocks = {
            let mut idle = self.state.lock();
            idle.closed = true;
            idle.drain()
        };
        drop(blocks);
    }
}
