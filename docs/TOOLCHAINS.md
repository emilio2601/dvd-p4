# Toolchain and platform versions

Toolchains are pinned for reproducibility; dependency updates should be made as
explicit, tested changes rather than by floating CI.

## Host workspace

| Component | Pinned version |
| --- | --- |
| Rust / Cargo language toolchain | 1.98.0 |
| Rust edition | 2024 |
| Minimum supported Rust version | 1.98 |
| Required components | rustfmt, clippy |

The root `rust-toolchain.toml` selects this version automatically.

## ESP32-P4 firmware

| Component | Pinned version |
| --- | --- |
| Rust compiler | nightly-2026-07-29 (`rustc 1.99.0-nightly`) |
| Rust component | rust-src |
| Target | riscv32imafc-esp-espidf |
| ESP-IDF | v5.5.3 |
| esp-idf-svc | 0.52.1 |
| embuild | 0.33 |
| cargo-generate | 0.23.14 |
| ldproxy | 0.3.5 |
| espflash | 4.5.0 |

The package remains on the template-supported ESP-IDF 5.5.3 combination rather
than making the decoder depend on partial compatibility with a newer IDF.
Evaluate an IDF upgrade as a separate tested change when a required P4 feature
justifies it.

The ESP Rust nightly is the newest version verified to build this package, not
the newest published nightly. Starting with `nightly-2026-07-30`, Rust's `std`
filesystem implementation references `libc::AT_FDCWD` for this target, while
the current `libc` crate does not expose that constant on ESP-IDF. Both
`nightly-2026-07-30` and `nightly-2026-08-24` fail while rebuilding `std`;
`nightly-2026-07-29` completes the release build. Re-test the latest nightly
when either Rust or `libc` lands the compatibility fix.

## Installed host prerequisites

The verified development machine has Apple Clang 17, CMake 4.0.1, and Python
3.13.2. ESP-IDF 6 requires Python 3.10 or newer; the selected IDF 5.5.3 toolchain
is also covered.

Check versions with:

```sh
rustc --version --verbose
cargo --version --verbose
rustup run nightly-2026-07-29 rustc --version --verbose
cargo generate --version
cargo install --list | grep -E 'cargo-generate|ldproxy|espflash'
espflash --version
clang --version
cmake --version
python3 --version
```

Run embedded Cargo commands from `platform/esp32p4`; its pinned nightly and target
configuration are deliberately isolated from the host workspace.
