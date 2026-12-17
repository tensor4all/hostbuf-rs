# hostbuf

**Design stage.** The first release is planned. There is no published crate yet.

`hostbuf` will provide fixed-length host buffers and a bounded pool for Rust programs that reuse CPU memory. It is designed for numerical libraries that need both short-lived scratch space and outputs that can outlive the engine that produced them.

## Planned ownership model

- Adopt an existing `Vec<T>` without moving its elements.
- Borrow uninitialized storage for a full-overwrite kernel, or request a filled buffer when the kernel reads before writing.
- Reuse storage across element types when its size and alignment suffice. Keep the original allocation layout for release.
- Return memory to its owner on final drop, including on another thread. An exclusively owned foreign allocation carries its producer’s release action.

The caller owns the pool and sets its retention limit. Each library keeps its own shape, device, scheduling and language-binding rules. The crate will depend only on the Rust standard library.

See the [0.1 implementation issue](https://github.com/tensor4all/hostbuf-rs/issues/1) for the proposed API, safety requirements and verification plan. The first planned consumer is [tenferro](https://github.com/tensor4all/tenferro-rs/issues/3204).
