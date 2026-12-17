use std::cell::Cell;
fn require_sync<T: Sync>() {}
fn main() {
    require_sync::<hostbuf::Buffer<Cell<u8>>>();
}
