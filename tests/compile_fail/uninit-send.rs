use std::rc::Rc;
fn require_send<T: Send>() {}
fn main() {
    require_send::<hostbuf::UninitBuffer<Rc<u8>>>();
}
