# hostbuf 0.1 design record

## Allocation ownership

A Global owner stores the original Vec directly. Pool and Foreign owners are only constructed for non-ZST `Copy + 'static` elements. `Copy` excludes drop glue; the unsafe initialization boundary establishes validity before a raw owner exposes typed slices. Type erasure in idle storage is safe even if a previous type was not `Send`: the pool neither interprets nor drops values there. Typed owners retain the element's thread traits. Pool leases carry one Arc to the return state; the idle store contains only raw blocks and cannot form a cycle.

The allocation base and Layout never change on checkout. Pool Vec export requires full equality with the layout of a typed Vec of the resulting capacity (including alignment and divisibility), then takes the block out of the lease before transfer. Other raw owners copy the initialized prefix while the source is still live. Foreign memory never enters the pool or the global deallocation path. The callback is Sync by encapsulation, not by requiring the closure itself to support shared access.

## Retention and locking

The store is a sorted Vec of live blocks keyed by `(bytes, alignment)`. A lower-bound search skips all smaller sizes; a scan over the remaining live entries checks alignment or exact Vec compatibility. There are no empty bins or historical size classes to scan. Lookup may still scan a suffix of incompatible live blocks, and removal/insertion can shift entries. Revisit the index if workloads show a large idle working set of incompatible layouts.

Returns cache only blocks that fit, evicting smallest blocks first (including the incoming block as a candidate). Byte accounting uses the original layout. Limit changes publish the new cap before trimming; concurrent snapshots can see trimming in progress. Each victim is detached under lock and freed outside it. Clear and shutdown detach the whole idle store; shutdown also marks the state closed under lock. Allocation, metadata reservation/release, initialization, and user callbacks occur outside the bookkeeping lock. Metadata capacity stays available in warmed cycles; if a reservation fails on return the payload is freed instead of cached.

## Checks

Run `cargo test --test allocations -- --nocapture` for owner sizes and allocation calls. On arm64 macOS with Rust 1.96.0: `Pool` 8 bytes, `Buffer<u64>` 48 bytes, `UninitBuffer<u64>` 48 bytes. The measured cold lease cycle made 3 allocation calls after pool creation; 100 pairs of warmed raw/filled leases and 100 warmed Vec checkout/donation cycles each made 0. These are allocation counts, not timings or stable ABI guarantees.
