#![doc = include_str!("../README.md")]
#![deny(unsafe_op_in_unsafe_fn)]

use std::{
    alloc::Layout,
    fmt,
    marker::PhantomData,
    mem::{self, MaybeUninit},
    ptr::{self, NonNull},
    slice,
    sync::Arc,
};

mod pool;
use pool::State;
pub use pool::{Pool, Stats};

/// A rejected allocation request or foreign span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Raw storage cannot represent zero-sized elements.
    ZeroSizedElement,
    /// The array layout is not representable.
    LayoutOverflow,
    /// Required bytes exceed the pool's explicit limit.
    LimitExceeded,
    /// The global allocator refused the allocation.
    AllocationFailed,
    /// A nonempty foreign span had a null base.
    NullPointer,
    /// A foreign base did not meet the element alignment.
    MisalignedPointer,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroSizedElement => "zero-sized element in raw storage",
            Self::LayoutOverflow => "array layout overflow",
            Self::LimitExceeded => "request exceeds pool byte limit",
            Self::AllocationFailed => "host allocation failed",
            Self::NullPointer => "nonempty foreign span has a null pointer",
            Self::MisalignedPointer => "misaligned foreign pointer",
        })
    }
}
impl std::error::Error for Error {}

fn array<T>(len: usize) -> Result<Layout, Error> {
    if mem::size_of::<T>() == 0 {
        return Err(Error::ZeroSizedElement);
    }
    Layout::array::<T>(len).map_err(|_| Error::LayoutOverflow)
}

struct Block {
    base: NonNull<u8>,
    layout: Layout,
}
// SAFETY: exclusively owned global bytes; no typed destructor or thread affinity.
unsafe impl Send for Block {}
// SAFETY: shared access to Block cannot mutate its allocation.
unsafe impl Sync for Block {}
impl Block {
    fn new(layout: Layout) -> Result<Self, Error> {
        assert_ne!(layout.size(), 0);
        // SAFETY: array layout is valid and nonzero.
        let base =
            NonNull::new(unsafe { std::alloc::alloc(layout) }).ok_or(Error::AllocationFailed)?;
        Ok(Self { base, layout })
    }
    fn from_vec<T: Copy>(vec: Vec<T>) -> Option<Self> {
        let layout = array::<T>(vec.capacity()).ok()?;
        if layout.size() == 0 {
            return None;
        }
        let mut vec = mem::ManuallyDrop::new(vec);
        let base = NonNull::new(vec.as_mut_ptr().cast()).expect("Vec base is non-null");
        Some(Self { base, layout })
    }
    fn capacity<T>(&self) -> Option<usize> {
        let capacity = self.layout.size().checked_div(mem::size_of::<T>())?;
        (Layout::array::<T>(capacity).ok()? == self.layout).then_some(capacity)
    }
    /// Caller must guarantee the first `len` elements are valid owned T values.
    unsafe fn into_vec<T>(self, len: usize, capacity: usize) -> Vec<T> {
        debug_assert_eq!(self.capacity::<T>(), Some(capacity));
        let block = mem::ManuallyDrop::new(self);
        // SAFETY: exact original global layout; caller guarantees initialized prefix;
        // ManuallyDrop disarms deallocation before Vec takes exclusive ownership.
        unsafe { Vec::from_raw_parts(block.base.as_ptr().cast(), len, capacity) }
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: original global allocation, nonzero layout, and sole ownership.
        unsafe { std::alloc::dealloc(self.base.as_ptr(), self.layout) }
    }
}

struct Lease {
    block: Option<Block>,
    state: Arc<State>,
    retain: bool,
}
impl Lease {
    fn ptr<T>(&self) -> NonNull<T> {
        self.block
            .as_ref()
            .map_or_else(NonNull::dangling, |b| b.base.cast())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if self.retain {
            if let Some(block) = self.block.take() {
                self.state.put(block);
            }
        }
    }
}

struct Release(Box<dyn FnOnce() + Send>);
// SAFETY: no shared access to the action is exposed; it can only be moved out
// of the wrapper by value, and Send permits invocation on the dropping thread.
unsafe impl Sync for Release {}
struct Foreign {
    base: NonNull<u8>,
    release: Option<Release>,
}
// SAFETY: producer guarantees exclusive span ownership and any-thread release.
unsafe impl Send for Foreign {}
// SAFETY: raw pointer has no shared mutation API; Release is Sync.
unsafe impl Sync for Foreign {}
impl Drop for Foreign {
    fn drop(&mut self) {
        if let Some(Release(release)) = self.release.take() {
            release();
        }
    }
}

enum Owner<T> {
    Global(Vec<T>),
    Pool(Lease),
    Foreign(Foreign),
}

/// Fixed-length owned host data. Thread traits follow the element type.
pub struct Buffer<T> {
    owner: Owner<T>,
    len: usize,
}
impl<T> From<Vec<T>> for Buffer<T> {
    fn from(vec: Vec<T>) -> Self {
        Self {
            len: vec.len(),
            owner: Owner::Global(vec),
        }
    }
}
impl<T> Buffer<T> {
    /// Number of initialized elements.
    pub fn len(&self) -> usize {
        self.len
    }
    /// Whether the buffer has no elements.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Borrow initialized elements.
    pub fn as_slice(&self) -> &[T] {
        let base = match &self.owner {
            Owner::Global(vec) => return vec,
            Owner::Pool(lease) => lease.ptr(),
            Owner::Foreign(span) => span.base.cast(),
        };
        // SAFETY: raw owners have an initialized, aligned prefix of len values
        // within one allocation (or an aligned dangling base for length zero).
        unsafe { slice::from_raw_parts(base.as_ptr(), self.len) }
    }
    /// Exclusively borrow initialized elements.
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        let base = match &mut self.owner {
            Owner::Global(vec) => return vec,
            Owner::Pool(lease) => lease.ptr(),
            Owner::Foreign(span) => span.base.cast(),
        };
        // SAFETY: same initialized prefix as as_slice; &mut guarantees exclusivity.
        unsafe { slice::from_raw_parts_mut(base.as_ptr(), self.len) }
    }
    /// Recover the original Vec, transfer a layout-compatible pool allocation,
    /// or copy the initialized prefix and release the original owner.
    pub fn into_vec(self) -> Vec<T> {
        let Self { owner, len } = self;
        match owner {
            Owner::Global(vec) => vec,
            Owner::Pool(mut lease) => {
                if let Some(capacity) = lease.block.as_ref().and_then(Block::capacity::<T>) {
                    let block = lease.block.take().expect("checked above");
                    // SAFETY: capacity certifies the exact original layout and
                    // this Buffer owns an initialized prefix of len elements.
                    unsafe { block.into_vec(len, capacity) }
                } else {
                    // SAFETY: Pool owners guarantee an initialized Copy prefix.
                    unsafe { copy_prefix(lease.ptr::<T>(), len) }
                }
            }
            Owner::Foreign(span) => {
                // SAFETY: Foreign owners guarantee an initialized Copy prefix.
                unsafe { copy_prefix(span.base.cast(), len) }
            }
        }
    }
}

// Private: callers must uphold the raw-owner invariant (valid prefix, Copy T).
unsafe fn copy_prefix<T>(base: NonNull<T>, len: usize) -> Vec<T> {
    let mut vec = Vec::<T>::with_capacity(len);
    // SAFETY: only called for raw owners, which guarantee Copy T (no drop glue),
    // an initialized prefix, and non-ZST. The fresh destination cannot overlap.
    unsafe {
        ptr::copy_nonoverlapping(base.as_ptr(), vec.as_mut_ptr(), len);
        vec.set_len(len);
    }
    vec
}

impl<T: Copy + 'static> Buffer<T> {
    /// Adopt an external writable host span without copying. On validation
    /// failure returns the error and the original, uncalled action.
    ///
    /// # Safety
    /// On success, the nonempty span must have provenance for reads and writes
    /// of `len` valid initialized `T`s in one live allocation. Transfer exclusive
    /// access until release, including no outstanding asynchronous access. The
    /// allocation must remain valid until the action runs (or indefinitely if
    /// leaked). The action must release on any thread without unwinding; for a
    /// thread-affine producer supply a native enqueue action. No memory is
    /// accessed at length zero, but the action still runs on normal disposal.
    pub unsafe fn from_foreign<F: FnOnce() + Send + 'static>(
        base: *mut T,
        len: usize,
        release: F,
    ) -> Result<Self, (Error, F)> {
        if let Err(error) = array::<T>(len) {
            return Err((error, release));
        }
        if len != 0 && base.is_null() {
            return Err((Error::NullPointer, release));
        }
        if !base.is_null() && !base.is_aligned() {
            return Err((Error::MisalignedPointer, release));
        }
        let base = if len == 0 {
            NonNull::<T>::dangling()
        } else {
            NonNull::new(base).expect("validated above")
        };
        Ok(Self {
            len,
            owner: Owner::Foreign(Foreign {
                base: base.cast(),
                release: Some(Release(Box::new(release))),
            }),
        })
    }
}

/// Move-only raw pool lease. Dropping it does not inspect or drop its elements.
pub struct UninitBuffer<T> {
    lease: Lease,
    len: usize,
    element: PhantomData<T>,
}
impl<T> UninitBuffer<T> {
    /// Write elements without requiring prior initialization.
    pub fn as_mut_slice(&mut self) -> &mut [MaybeUninit<T>] {
        // SAFETY: lease guarantees size/alignment, &mut ensures exclusive access,
        // and MaybeUninit permits every storage state.
        unsafe { slice::from_raw_parts_mut(self.lease.ptr::<MaybeUninit<T>>().as_ptr(), self.len) }
    }
    /// Access the requested prefix as possibly uninitialized bytes, including padding.
    pub fn as_bytes_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        // SAFETY: same exclusive lease, with checked array size; byte view does
        // not read uninitialized bytes or expose the allocation's unused tail.
        unsafe {
            slice::from_raw_parts_mut(
                self.lease.ptr::<MaybeUninit<u8>>().as_ptr(),
                self.len * mem::size_of::<T>(),
            )
        }
    }
    /// Expose the initialized prefix as a typed buffer.
    ///
    /// # Safety
    /// Every element must be fully initialized as a valid `T` (padding need not
    /// be initialized), and there must be no outstanding asynchronous access.
    pub unsafe fn assume_init(self) -> Buffer<T> {
        Buffer {
            len: self.len,
            owner: Owner::Pool(self.lease),
        }
    }
}

#[cfg(test)]
mod tests;
