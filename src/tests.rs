use super::*;
use std::{
    cell::Cell,
    panic::catch_unwind,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    thread,
};

#[test]
fn vec_owners_preserve_capacity_and_drop_glue() {
    struct Dropper<'a>(&'a Cell<usize>);
    impl Drop for Dropper<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let count = Cell::new(0);
    let mut vec = Vec::with_capacity(8);
    vec.push(Dropper(&count));
    let ptr = vec.as_ptr();
    let vec = Buffer::from(vec).into_vec();
    assert_eq!(vec.as_ptr(), ptr);
    assert_eq!(vec.capacity(), 8);
    assert_eq!(count.get(), 0);
    drop(vec);
    assert_eq!(count.get(), 1);
    struct Z;
    impl Drop for Z {
        fn drop(&mut self) {
            Z_DROPS.fetch_add(1, Relaxed);
        }
    }
    static Z_DROPS: AtomicUsize = AtomicUsize::new(0);
    drop(Buffer::from(vec![Z, Z]).into_vec());
    assert_eq!(Z_DROPS.load(Relaxed), 2);
    let vec = Buffer::from(Vec::<u8>::with_capacity(5)).into_vec();
    assert!(vec.is_empty());
    assert_eq!(vec.capacity(), 5);
}

#[test]
fn fit_export_and_counters() {
    let pool = Pool::new(128);
    let vec = vec![1_f64; 3];
    let base = vec.as_ptr();
    pool.donate(vec);
    let out = pool.acquire_filled(1, [2_f64; 2]).unwrap();
    assert_eq!(out.as_slice().as_ptr().cast(), base);
    assert_eq!(pool.stats().idle_bytes(), 0);
    let copy = out.into_vec();
    assert_ne!(copy.as_ptr().cast(), base);
    assert_eq!(copy, [[2., 2.]]);
    assert_eq!(pool.stats().idle_bytes(), 24);
    let out = pool.acquire_filled(2, 3_f64).unwrap();
    let vec = out.into_vec();
    assert_eq!(vec.as_ptr(), base);
    assert_eq!(vec.capacity(), 3);
    assert_eq!(vec, [3., 3.]);
    assert_eq!(pool.stats().hits(), 2);
    assert_eq!(pool.stats().misses(), 0);
    assert_eq!(pool.stats().idle_count(), 0);
}

#[test]
fn layout_selection() {
    #[repr(align(32))]
    #[derive(Clone, Copy)]
    struct Wide(u8);
    let pool = Pool::new(256);
    let bytes = vec![0u8; 32];
    let byte_ptr = bytes.as_ptr();
    pool.donate(bytes);
    let wide = pool.acquire_filled(1, Wide(7)).unwrap();
    assert_eq!(wide.as_slice()[0].0, 7);
    let wide_ptr = wide.as_slice().as_ptr();
    assert_eq!(wide_ptr.addr() % 32, 0);
    assert_eq!(pool.stats().misses(), 1);
    drop(wide);
    let bytes = pool.acquire_vec::<u8>(24).unwrap();
    assert_eq!(bytes.as_ptr(), byte_ptr);
    let bytes = pool.acquire_filled(12, 2u8).unwrap();
    assert_eq!(bytes.as_slice().as_ptr(), wide_ptr.cast());
    drop(bytes);
    let other = pool.acquire_vec::<u8>(12).unwrap();
    assert_ne!(other.as_ptr(), wide_ptr.cast());
    assert_eq!(pool.stats().idle_bytes(), 32);
    let pool = Pool::new(128);
    pool.donate(vec![0u32; 5]);
    pool.donate(vec![[0u32; 3]; 2]);
    let vec = pool.acquire_vec::<[u32; 3]>(1).unwrap();
    assert_eq!(vec.capacity(), 2);
    assert_eq!(pool.stats().idle_bytes(), 20);
}

// Same fixed set of idle blocks, donated in two orders: the pair of equal-size
// blocks is swapped so the outcome cannot come from insertion order.
fn raw_checkout_scenario(more_aligned_first: bool) {
    let pool = Pool::new(128);
    let large = vec![0u8; 32];
    let small = vec![0u32; 2];
    let less_aligned = vec![0u8; 16];
    let more_aligned = vec![0u32; 4];
    let large_ptr = large.as_ptr();
    let small_ptr = small.as_ptr();
    let less_aligned_ptr = less_aligned.as_ptr();
    let more_aligned_ptr = more_aligned.as_ptr();
    pool.donate(large);
    if more_aligned_first {
        pool.donate(more_aligned);
        pool.donate(less_aligned);
    } else {
        pool.donate(less_aligned);
        pool.donate(more_aligned);
    }
    pool.donate(small);

    // Smallest capacity wins even though a larger block was donated first.
    let mut first = pool.acquire_uninit::<u8>(8).unwrap();
    assert_eq!(first.as_bytes_mut().as_ptr().cast(), small_ptr.cast::<u8>());
    assert_eq!(pool.stats().hits(), 1);
    assert_eq!(pool.stats().misses(), 0);
    assert_eq!(pool.stats().idle_count(), 3);
    assert_eq!(pool.stats().idle_bytes(), 64);

    // Among the two equal-size blocks the smallest adequate alignment wins.
    let mut second = pool.acquire_uninit::<u8>(8).unwrap();
    assert_eq!(
        second.as_bytes_mut().as_ptr().cast(),
        less_aligned_ptr.cast::<u8>()
    );
    assert_eq!(pool.stats().hits(), 2);
    assert_eq!(pool.stats().misses(), 0);
    assert_eq!(pool.stats().idle_count(), 2);
    assert_eq!(pool.stats().idle_bytes(), 48);

    // Only the 32-byte block can satisfy 17 bytes; it is not taken earlier.
    let mut third = pool.acquire_uninit::<u8>(17).unwrap();
    assert_eq!(third.as_bytes_mut().as_ptr().cast(), large_ptr.cast::<u8>());
    assert_eq!(pool.stats().hits(), 3);
    assert_eq!(pool.stats().idle_bytes(), 16);

    // The more-aligned 16-byte block is still idle and is only now reused.
    let mut fourth = pool.acquire_uninit::<u8>(9).unwrap();
    assert_eq!(
        fourth.as_bytes_mut().as_ptr().cast(),
        more_aligned_ptr.cast::<u8>()
    );
    assert_eq!(pool.stats().hits(), 4);
    assert_eq!(pool.stats().misses(), 0);
    assert_eq!(pool.stats().idle_count(), 0);
    assert_eq!(pool.stats().idle_bytes(), 0);

    drop((first, second, third, fourth));
    assert_eq!(pool.stats().idle_count(), 4);
    assert_eq!(pool.stats().idle_bytes(), 72);
}

#[test]
fn raw_checkout_prefers_smallest_capacity_then_alignment() {
    raw_checkout_scenario(false);
    raw_checkout_scenario(true);
}

#[test]
fn raw_checkout_skips_under_aligned_block() {
    let pool = Pool::new(64);
    let bytes = vec![0u8; 16];
    let bytes_ptr = bytes.as_ptr();
    pool.donate(bytes);
    // A 4-byte-aligned request cannot use the 1-byte-aligned idle block.
    let mut words = pool.acquire_uninit::<u32>(3).unwrap();
    assert_eq!(words.as_bytes_mut().as_ptr().addr() % 4, 0);
    assert_eq!(pool.stats().hits(), 0);
    assert_eq!(pool.stats().misses(), 1);
    assert_eq!(pool.stats().idle_bytes(), 16);
    // The skipped block is still the exact fit for a 1-byte-aligned request.
    let mut tail = pool.acquire_uninit::<u8>(16).unwrap();
    assert_eq!(tail.as_bytes_mut().as_ptr().cast(), bytes_ptr);
    assert_eq!(pool.stats().hits(), 1);
    assert_eq!(pool.stats().misses(), 1);
    assert_eq!(pool.stats().idle_bytes(), 0);
    drop((words, tail));
    assert_eq!(pool.stats().idle_count(), 2);
    assert_eq!(pool.stats().idle_bytes(), 28);
}

#[test]
fn requests_limits_clear_and_reclaim() {
    let pool = Pool::new(64);
    assert_eq!(
        pool.acquire_uninit::<u16>(usize::MAX).err(),
        Some(Error::LayoutOverflow)
    );
    assert_eq!(
        pool.acquire_uninit::<()>(0).err(),
        Some(Error::ZeroSizedElement)
    );
    assert_eq!(
        pool.acquire_uninit::<u8>(65).err(),
        Some(Error::LimitExceeded)
    );
    assert!(pool.acquire_filled(0, 0u32).unwrap().into_vec().is_empty());
    assert_eq!(pool.stats(), Stats::default());
    pool.donate(vec![0u8; 8]);
    pool.donate(vec![0u8; 16]);
    pool.donate(vec![0u8; 32]);
    pool.set_byte_limit(32);
    assert_eq!(pool.byte_limit(), 32);
    assert_eq!(pool.stats().idle_count(), 1);
    assert_eq!(pool.stats().limit_evictions(), 2);
    let leased = pool.acquire_filled_with_retention(1, 1u8, false).unwrap();
    pool.clear();
    Pool::new(64).reclaim(leased);
    assert_eq!(pool.stats().idle_bytes(), 32);
    let leased = pool.acquire_filled(32, 0u8).unwrap();
    pool.set_byte_limit(0);
    drop(leased);
    assert_eq!(pool.stats().limit_evictions(), 3);
    assert_eq!(pool.stats().hits(), 2);
    assert_eq!(pool.stats().misses(), 0);
    assert_eq!(pool.stats().clears(), 1);
    assert_eq!(pool.stats().idle_count(), 0);
    pool.set_byte_limit(32);
    drop(pool.acquire_filled_with_retention(1, 1u8, false).unwrap());
    pool.donate_with_retention(vec![1u8], false);
    assert_eq!(pool.stats().idle_bytes(), 0);
    pool.reclaim(Buffer::from(vec![1u8; 12]));
    assert_eq!(pool.stats().idle_bytes(), 12);
    assert_eq!(pool.acquire_vec_filled(4, 99u8).unwrap(), [99; 4]);
}

#[test]
fn reclaim_with_retention_global_policy() {
    let pool = Pool::new(128);
    let mut single = Vec::with_capacity(1);
    single.extend([1_f64]);
    assert_eq!(single.capacity(), 1);
    pool.reclaim_with_retention(Buffer::from(single), false);
    assert_eq!(pool.stats().idle_count(), 0);

    let empty = Vec::<f64>::with_capacity(8);
    assert_eq!(empty.len(), 0);
    pool.reclaim_with_retention(Buffer::from(empty), false);
    assert_eq!(pool.stats().idle_count(), 1);
    assert_eq!(pool.stats().idle_bytes(), 8 * std::mem::size_of::<f64>());

    let mut one = Vec::<f64>::with_capacity(8);
    one.push(2_f64);
    assert_eq!(one.len(), 1);
    pool.reclaim_with_retention(Buffer::from(one), false);
    assert_eq!(pool.stats().idle_count(), 2);
    assert_eq!(
        pool.stats().idle_bytes(),
        2 * 8 * std::mem::size_of::<f64>()
    );
}

#[test]
fn reclaim_with_retention_pool_owner_returns_to_pool() {
    let pool = Pool::new(64);
    let buf = pool.acquire_filled(2, 7_f64).unwrap();
    let base = buf.as_slice().as_ptr();
    pool.reclaim_with_retention(buf, false);
    assert_eq!(pool.stats().idle_count(), 1);
    assert_eq!(pool.stats().idle_bytes(), 2 * std::mem::size_of::<f64>());
    let next = pool.acquire_filled(2, 8_f64).unwrap();
    assert_eq!(next.as_slice().as_ptr(), base);
    assert_eq!(pool.stats().hits(), 1);
    assert_eq!(pool.stats().misses(), 1);
}

#[test]
fn reclaim_with_retention_foreign_owner_releases_once() {
    let pool = Pool::new(64);
    let released = Arc::new(AtomicUsize::new(0));
    let on_release = Arc::clone(&released);
    let mut backing = vec![1u32, 2];
    let base = backing.as_mut_ptr();
    // SAFETY: backing owns the exclusive initialized span and is freed only by
    // the non-unwinding any-thread action. No asynchronous access.
    let buf = unsafe {
        Buffer::from_foreign(base, 2, move || {
            on_release.fetch_add(1, Relaxed);
            drop(backing);
        })
    }
    .ok()
    .unwrap();
    pool.reclaim_with_retention(buf, false);
    assert_eq!(released.load(Relaxed), 1);
    assert_eq!(pool.stats().idle_count(), 0);
    assert_eq!(pool.stats().idle_bytes(), 0);
}

#[test]
fn partial_writes_and_unwind() {
    let pool = Pool::new(16);
    let base;
    {
        let mut raw = pool.acquire_uninit::<bool>(4).unwrap();
        base = raw.as_bytes_mut().as_ptr();
        raw.as_bytes_mut()[0].write(255);
        let mut other = pool.acquire_uninit::<bool>(4).unwrap();
        assert_ne!(base, other.as_bytes_mut().as_ptr());
        other.as_mut_slice()[2].write(false);
        assert!(catch_unwind(move || {
            let _keep_alive = other;
            panic!("interrupted initialization");
        })
        .is_err());
    }
    let mut out = pool.acquire_filled(4, true).unwrap();
    assert_eq!(out.as_slice().as_ptr().cast(), base);
    assert_eq!(out.as_slice(), &[true; 4]);
    out.as_mut_slice()[2] = false;
    assert!(!out.as_slice()[2]);
    assert_eq!(pool.stats().hits(), 1);
    assert_eq!(pool.stats().misses(), 2);
}

#[test]
fn foreign_release_copy_reentry_and_move() {
    let pool = Arc::new(Pool::new(64));
    let mut backing = vec![4u32, 9];
    let base = backing.as_mut_ptr();
    let released = Arc::new(AtomicUsize::new(0));
    let on_release = Arc::clone(&released);
    let on_pool = Arc::clone(&pool);
    let cell = Cell::new(1); // Send but not Sync.
                             // SAFETY: backing owns the exclusive initialized span and is freed only
                             // by the non-unwinding any-thread action. No asynchronous access.
    let mut buf = unsafe {
        Buffer::from_foreign(base, 2, move || {
            on_release.fetch_add(cell.get(), Relaxed);
            on_pool.clear();
            drop(backing);
        })
    }
    .ok()
    .unwrap();
    fn sync<T: Sync>(_: &T) {}
    sync(&buf);
    buf.as_mut_slice()[1] = 8;
    assert_eq!(buf.as_slice(), &[4, 8]);
    let vec = thread::spawn(move || buf.into_vec()).join().unwrap();
    assert_ne!(vec.as_ptr(), base);
    assert_eq!(vec, [4, 8]);
    assert_eq!(released.load(Relaxed), 1);
    assert_eq!(pool.stats().clears(), 1);
}

#[test]
fn foreign_errors_and_empty() {
    let count = Arc::new(AtomicUsize::new(0));
    for (base, len, expected) in [
        (ptr::null_mut(), 1, Error::NullPointer),
        (ptr::without_provenance_mut(1), 1, Error::MisalignedPointer),
        (ptr::null_mut(), usize::MAX, Error::LayoutOverflow),
    ] {
        let release = {
            let count = Arc::clone(&count);
            move || {
                count.fetch_add(1, Relaxed);
            }
        };
        // SAFETY: these arguments fail validation before adoption or access.
        let (error, action) = unsafe { Buffer::<u64>::from_foreign(base, len, release) }
            .err()
            .unwrap();
        assert_eq!(error, expected);
        action();
    }
    let released = Arc::clone(&count);
    // SAFETY: empty adoption accesses no memory; action is any-thread and non-unwinding.
    let mut empty = unsafe {
        Buffer::<u64>::from_foreign(ptr::null_mut(), 0, move || {
            released.fetch_add(1, Relaxed);
        })
    }
    .ok()
    .unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.as_mut_slice(), &mut []);
    Pool::new(0).reclaim(empty);
    assert_eq!(count.load(Relaxed), 4);
}

#[test]
fn shutdown_races_and_surviving_output() {
    for _ in 0..8 {
        let pool = Pool::new(128);
        let a = pool.acquire_filled(4, 2u64).unwrap();
        let b = pool.acquire_filled(8, 3u64).unwrap();
        let c = pool.acquire_uninit::<u8>(16).unwrap();
        drop(c);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let worker = Arc::clone(&barrier);
        let join = thread::spawn(move || {
            worker.wait();
            drop(a);
        });
        barrier.wait();
        drop(pool);
        join.join().unwrap();
        assert_eq!(b.as_slice(), &[3; 8]);
        drop(b);
    }
}
