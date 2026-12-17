use hostbuf::{Buffer, Pool, UninitBuffer};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    hint::black_box,
    mem::size_of,
};

thread_local! {
    static ALLOCS: Cell<Option<usize>> = const { Cell::new(None) };
}
struct Counting;
// SAFETY: forwards unchanged layouts and pointers to System; the thread-local
// counter uses no allocation and cannot unwind for the measured counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|counter| {
            counter.set(counter.get().map(|n| n.saturating_add(1)));
        });
        // SAFETY: GlobalAlloc's caller supplies a valid nonzero layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, base: *mut u8, layout: Layout) {
        // SAFETY: all allocations come from System with the original layout.
        unsafe { System.dealloc(base, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn count(f: impl FnOnce()) -> usize {
    ALLOCS.set(Some(0));
    f();
    ALLOCS.replace(None).unwrap()
}

#[test]
fn warmed_cycles_do_not_allocate() {
    let pool = Pool::new(256);
    let cold = count(|| drop(black_box(pool.acquire_filled(8, 1u64).unwrap())));
    let raw = count(|| {
        for _ in 0..100 {
            drop(black_box(pool.acquire_uninit::<u8>(23).unwrap()));
            drop(black_box(pool.acquire_filled(4, 2u64).unwrap()));
        }
    });
    let vec = count(|| {
        for _ in 0..100 {
            pool.donate(black_box(pool.acquire_vec_filled(8, 1u64).unwrap()));
        }
    });
    println!(
        "owner sizes: Pool={}, Buffer<u64>={}, UninitBuffer<u64>={}; allocation calls: cold={cold}, warm leases={raw}, warm Vec={vec}",
        size_of::<Pool>(), size_of::<Buffer<u64>>(), size_of::<UninitBuffer<u64>>()
    );
    assert_eq!((raw, vec), (0, 0));
}
