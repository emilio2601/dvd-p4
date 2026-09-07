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
| esp-idf-sys | 0.37.2 |
| esp_tinyusb | 2.2.1 |
| TinyUSB component | 0.21.0~1 |
| embuild | 0.33 |
| cargo-generate | 0.23.14 |
| ldproxy | 0.3.5 |
| espflash | 4.5.0 |
| esptool.py (ESP-IDF environment) | 4.12.0 |

The package remains on the template-supported ESP-IDF 5.5.3 combination rather
than making the decoder depend on partial compatibility with a newer IDF.
Evaluate an IDF upgrade as a separate tested change when a required P4 feature
justifies it.

`platform/esp32p4/components_esp32p4.lock` is source-controlled and pins both
USB components. The local C compatibility shim works around the current
`esp-idf-sys` TinyUSB bindgen/include mismatch; it is not a stable interface.
Upgrade `esp-idf-sys`, ESP-IDF, or either USB component only as one coordinated
change with a clean `usb-test` build and board self-test.

The pinned nightly avoids an ESP-IDF `std`/`libc` incompatibility around
`AT_FDCWD`. Advance it only with a clean firmware rebuild.

## Host prerequisites

Firmware builds require Clang/libclang, CMake, Python 3, `cargo-generate`,
`ldproxy`, and `espflash` in addition to the pinned Rust toolchain. The
ESP-IDF-managed Python environment supplies the pinned `esptool.py` used by the
P4 flash runner.

Check versions with:

```sh
rustc --version --verbose
cargo --version --verbose
rustup run nightly-2026-07-29 rustc --version --verbose
cargo generate --version
cargo install --list | grep -E 'cargo-generate|ldproxy|espflash'
espflash --version
platform/esp32p4/.embuild/espressif/python_env/idf5.5_py3.13_env/bin/python3 \
  -m esptool version
clang --version
cmake --version
python3 --version
```

Run embedded Cargo commands from `platform/esp32p4`; its pinned nightly and target
configuration are deliberately isolated from the host workspace.
