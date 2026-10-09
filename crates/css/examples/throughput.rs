//! Host measurement. Use firmware css-benchmark for P4 cycle measurements.
use std::{hint::black_box, time::Instant};
fn main() {
    let encrypted = *include_bytes!("../tests/fixtures/sector.css");
    let mut data = encrypted;
    let sectors = 10_000_u32;
    let started = Instant::now();
    for _ in 0..sectors {
        data.copy_from_slice(black_box(&encrypted));
        dvd_p4_css::descramble(
            black_box(&mut data),
            black_box([0x12, 0x34, 0x56, 0x78, 0x9a]),
        );
    }
    let seconds = started.elapsed().as_secs_f64();
    assert_eq!(data, *include_bytes!("../tests/fixtures/sector.clear"));
    println!(
        "css scalar sectors={sectors} seconds={seconds:.6} MiB/s={:.3}",
        f64::from(sectors) * 2048.0 / seconds / 1_048_576.0
    );
}
