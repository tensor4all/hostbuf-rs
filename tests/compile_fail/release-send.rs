use std::rc::Rc;
fn main() {
    let local = Rc::new(1);
    let _ = unsafe {
        hostbuf::Buffer::<u8>::from_foreign(std::ptr::null_mut(), 0, move || drop(local))
    };
}
