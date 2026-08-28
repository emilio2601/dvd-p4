# ESP32-P4 platform package

This is an isolated Rust `std` application built on ESP-IDF for the
`riscv32imafc-esp-espidf` target. It is excluded from the root host workspace so
host tests do not require Espressif's toolchain or SDK.

Pinned baseline:

- `nightly-2026-07-29` with `rust-src` (latest verified compatible nightly)
- ESP-IDF `v5.5.3`
- `esp-idf-svc` `0.52.1`
- `embuild` `0.33`
- `ldproxy` `0.3.5`
- `espflash` `4.5.0`

Initial platform work:

1. Build and flash the current `DVD-P4 BRINGUP READY` program.
2. Record the actual board and ESP32-P4 silicon revision.
3. Add `mem`, then `inspect-m2v`, `decode-test`, and `benchmark` commands.
4. Keep SDMMC, PSRAM allocation, logging, timers, and serial handling here.

Do not put target configuration in the workspace root. Run embedded commands
from this directory so Cargo discovers the local configuration:

```sh
cargo build --release --locked
cargo run --release --locked
```

PSRAM settings remain unpinned until the exact board/module is known. P4 silicon
revision compatibility must also be checked with `espflash board-info` before
adding a production `sdkconfig.defaults` profile.
