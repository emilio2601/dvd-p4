//! Synthetic scalar CSS cycle benchmark. No drive or commercial media is used.
pub fn run() {
    let encrypted = *include_bytes!("../../../crates/css/tests/fixtures/sector.css");
    let clear = include_bytes!("../../../crates/css/tests/fixtures/sector.clear");
    let mut sector = encrypted;
    let mut cycles = 0_u64;
    let mut maximum = 0_u32;
    for _ in 0..1000 {
        sector.copy_from_slice(core::hint::black_box(&encrypted));
        let start = crate::cycles::cycle_count();
        dvd_p4_css::descramble(
            core::hint::black_box(&mut sector),
            core::hint::black_box([0x12, 0x34, 0x56, 0x78, 0x9a]),
        );
        let elapsed = crate::cycles::cycle_count().wrapping_sub(start);
        cycles += u64::from(elapsed);
        maximum = maximum.max(elapsed);
        assert_eq!(&sector, clear);
    }
    // SDK configuration sets the P4 CPU clock to 400 MHz.
    log::info!(
        "css_scalar sectors=1000 cycles={cycles} max_sector_cycles={maximum} bytes_per_second={}",
        2048_u64 * 1000 * 400_000_000 / cycles.max(1)
    );
}
