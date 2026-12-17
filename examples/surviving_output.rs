use hostbuf::{Error, Pool};

fn main() -> Result<(), Error> {
    let pool = Pool::new(1024);
    let output = pool.acquire_filled(4, 2.0_f64)?;
    drop(pool);
    std::thread::spawn(move || assert_eq!(output.as_slice(), &[2.0; 4]))
        .join()
        .unwrap();
    Ok(())
}
