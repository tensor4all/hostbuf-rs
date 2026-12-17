use hostbuf::{Error, Pool};

fn main() -> Result<(), Error> {
    let pool = Pool::new(1024);
    let mut scratch = pool.acquire_uninit::<u8>(64)?;
    for (i, byte) in scratch.as_bytes_mut().iter_mut().enumerate() {
        byte.write(i as u8);
    }
    // SAFETY: each byte was initialized above, with no outstanding access.
    let bytes = unsafe { scratch.assume_init() };
    assert_eq!(bytes.as_slice()[63], 63);
    drop(bytes);
    assert_eq!(pool.stats().idle_bytes(), 64);
    Ok(())
}
