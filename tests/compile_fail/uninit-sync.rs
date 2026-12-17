use std::cell::Cell;
fn require_sync<T: Sync>() {}
fn main() {
    require_sync::<hostbuf::UninitBuffer<Cell<u8>>>();
}
