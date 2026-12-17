# hostbuf

Owned CPU buffers and caller-owned reusable scratch, with no dependencies. Requires Rust 1.96.

```rust
use hostbuf::{Error, Pool};

fn main() -> Result<(), Error> {
    let pool = Pool::new(4096);
    let output = pool.acquire_filled(4, 1.5_f64)?;
    drop(pool);
    assert_eq!(output.as_slice(), &[1.5; 4]);
    Ok(())
}
```

- `Buffer<T>` has fixed length, shared and mutable slices, and `From<Vec<T>>` / `into_vec`. Original Vec owners keep their allocation, spare capacity, and drop semantics, including for zero-sized types.
- `Pool` is an untyped best-fit cache. `acquire_uninit` exposes `MaybeUninit` elements or bytes; use `acquire_filled` to initialize safely. The pool can be shared for checkouts. Its byte limit bounds each request and the idle cache, not total outstanding allocations. At zero, nonempty requests are rejected and nothing is retained. `clear` drops idle storage but doesn't invalidate leases. `stats` reports idle blocks/bytes, hits, misses, cap evictions and clear calls.
- `acquire_vec` and `acquire_vec_filled` hand out growable Vecs with compatible layouts. `donate` returns allocations explicitly; `reclaim` donates a Vec-backed `Buffer` or releases a leased/foreign `Buffer` to its original owner. The `*_with_retention` methods can skip fresh one-element leases and capacity-one donations.
- `Error` distinguishes unsupported ZST raw storage, layout overflow, requests over the limit, allocation failure, and null or misaligned foreign pointers. Empty requests for non-ZSTs do not allocate or look up a block. Foreign validation errors return the release action untouched.

## Safety contracts

Call `UninitBuffer::assume_init` only after writing valid values to every element, with no outstanding asynchronous access. Merely writing all the bytes does not guarantee a valid value (for example, a `bool` must be 0 or 1). Partial leases can be dropped normally.

`Buffer::from_foreign` requires provenance for an initialized, exclusively owned writable span in a single allocation. Keep it alive until release; no aliases or asynchronous accesses may remain. Release must be callable on any thread and must not unwind. Thread-affine producers must supply a native enqueue action. An empty span permits null and still invokes release. Export to Vec copies foreign data before releasing it. Thread traits of buffers follow `T`; the foreign action must be `Send`, but need not be `Sync`.

See `examples/` for byte scratch and a typed output moved across threads after pool shutdown. See `DESIGN.md` for the ownership and bookkeeping invariants.

Licensed under MIT or Apache-2.0, at your option.
