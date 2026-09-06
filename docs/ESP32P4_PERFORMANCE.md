# ESP32-P4 one-core performance

## Current live USB result

On 2026-09-06 EDT, the unified `usb-test` image decoded the complete requested
202,459,932-byte, 5,395-frame, 720x480 MPEG-2 elementary stream at **29.783
frames/s** end to end. The timed interval of 181,144,213 microseconds includes
USB ingress, incremental decode, EOF finalization, and frame-event accounting.
The input rate was 1.066 MiB/s and the output checksum was
`0xa1045667a253cbd7`. A 300-frame prefix reproduced the prior image's **28.839
frames/s** result exactly to the reported precision.

The ELF SHA-256 was
`9ee781dad681e832279a193204bd462894369e093a8d7375aaf40c7813bd1cc6`.
ESP-IDF pins the main task and all MPEG-2 decode work to CPU0; CPU1 runs only
the TinyUSB device task. The exact input digest, wire protocol, host command,
and shorter-prefix result are recorded in `docs/USB_STREAMING.md`. The same
image's buffered decode-only test passed all target and scalar-Q15 oracles and
measured **11,401,578.815 cycles/frame**, or **35.083 frames/s**, over five
iterations.

The immediately preceding feature-split USB image measured 30.083 frames/s on
the complete stream. The current end-to-end run is 0.62% below the stream's
30000/1001 frame rate, while its decode-only result retains 17.1% headroom.

## Claim and boundary

On 2026-09-05 EDT, the recorded final optimization image decoded a bounded,
representative 24 fps MPEG-2 I/P/B GOP at **15,353,821 cycles/frame**, or
**26.052 frames/s**, on one 400 MHz ESP32-P4 application core. The same image's
independently calibrated instrumented path measured **16,352,655 corrected
cycles/frame**, or **24.461 frames/s**. The uninstrumented result is 1,312,846
cycles/frame, or 7.9%, below the bare 24 fps video-decode budget of 16,666,667
cycles/frame.

The calibrated figure is retained historical evidence from that recorded
image. Per-stage profiling and probe calibration have since been removed from
the working firmware; the current harness reproduces only the uninstrumented
real-time measurement.

The cleaned current firmware was rebuilt, flashed, and measured twice on the
same board on 2026-09-05 EDT. Both five-iteration runs passed all target-kernel
oracles, the full scalar-Q15/real-time output comparison, the 65-frame count,
and the expected output checksum:

| Current run | Cycles/frame | Frames/s |
| --- | ---: | ---: |
| 1 | 15,324,136.169 | 26.103 |
| 2 | 15,323,345.800 | 26.104 |

The rebuilt ELF SHA-256 was
`5123e585ab235feba6eaac1d55a4b5cdce4a560eec3f1243ae0f7767cf9f2d6b`;
`espflash` reported a 791,984-byte application image. This directly verifies
that the cleanup retained the one-core real-time result.

This proves real-time elementary-stream video decoding only for the bounded
input and configuration below. It excludes program-stream demultiplexing,
navigation, audio, filesystem/storage I/O, serial transfer time, display
transfer, and presentation scheduling. The 7.9% margin is the available budget
before those player-level costs, not proof of complete DVD-player real time.

## Hardware and configuration

| Component | Measured value |
| --- | --- |
| SoC | ESP32-P4 revision 3.1 |
| CPU | one application core at 400 MHz |
| Crystal | 40 MHz |
| Flash | 16 MiB, DIO at 80 MHz for comparable images |
| PSRAM | 32 MiB generation-4 x16 in-package Hex-PSRAM at 250 MHz |
| PSRAM policy | capability allocation; no internal-RAM fallback for frames |
| Instruction/data policy | PSRAM execute-in-place, 256 KiB L2, 128-byte lines |
| Main task stack | 32 KiB with stack protection enabled |

The current settings are checked into `platform/esp32p4/sdkconfig.defaults`.
Earlier experiments used 200 MHz PSRAM and are not comparable to this final
result. The target advertises the silicon's unaligned scalar-access capability,
while every PIE vector coefficient block retains explicit 16-byte alignment.

The historical measured firmware ELF SHA-256 was
`e1995ec94b279548bf5ebb6feb55637054c37e47e610aa805d68cdc80cd9f291` and
occupied 996,400 bytes of the application partition.

## Bounded input and provenance

The source was a user-provided MPEG-2 elementary stream, 73,638,027 bytes,
with SHA-256
`72e8a2144b3862f66f36a6b4250f7b5b4c27f66cfcd30efb3e6bc24a0a84b368`.
The project's own syntax inspector identified progressive 720x480 Main
Profile video at 24000/1001 frames/s.

The measured sample begins at GOP time code 00:01:00:13. The GOP occupies
source byte range `[29,017,216, 29,270,770)`. Because it is open, its first two
B pictures require the preceding GOP. The independently decodable sample omits
only those pictures and concatenates source ranges
`[29,017,216, 29,048,226)` and `[29,069,906, 29,270,770)`. It contains 13
I/P/B pictures and has:

- size: 231,874 bytes;
- SHA-256: `714689dc01b75863c21aa3ebd20d1cf9c3e8c7593fdaf6b1c8b7a783d1aab098`;
- FNV-1a-64: `0xc96a27c9db876b93`; and
- optimized Q15 output checksum: `0x0a1e33358bfa7208`.

Neither the source, extracted sample, nor decoded derivatives are stored in the
repository. The source ranges and digests are the retained recipe; no command
used to create the original extract was recorded, so this note does not invent
one. Anyone reproducing the result must first reconstruct those exact bytes and
verify both digests.

## Measurement and correctness

The recorded final image used a four-slot PSRAM frame pool, excluded serial
transfer from its `rdcycle` intervals, and reported both an uninstrumented run
and the independently calibrated instrumented result above. Five complete
benchmark iterations decoded 65 frames in total and produced the expected
checksum on every iteration.

Before timing, the image requires exact agreement for:

- 123 motion-compensation cases against the scalar kernel;
- 8,707 Q15 IDCT and placement cases against the portable Q15 reference;
- 3,968 inverse-quantization cases against the scalar kernel; and
- the complete 13-picture stream against the scalar Q15/quantization oracle.

These are project regression and oracle checks, not a claim of complete IEEE
1180 or universal MPEG-2 decoder conformance. The codec and PIE derivations are
recorded in `docs/MPEG2_IDCT.md` and `docs/ESP32P4_OPTIMIZATIONS.md`.

## Reproducing with the current harness

Run embedded commands from `platform/esp32p4`. Every firmware build uses the
production optimized decoder. The `usb-test` feature adds the native-USB test
harness and cycle counter. Before timing, its buffered benchmark runs the three
target-kernel oracle suites, compares one complete scalar-Q15 decode against
one complete real-time decode, and warms the real-time path. Its timed loop then
runs only the production real-time decoder.

After reconstructing the exact sample and verifying its SHA-256 and FNV-1a-64,
build and flash the benchmark image using the checked-in runner configuration:

```sh
cargo build --release --locked --features usb-test
cargo run --release --locked --features usb-test
```

`cargo run` invokes the configured `espflash` runner with 16 MiB flash, DIO,
80 MHz flash frequency, and monitoring. A specific port may instead be supplied
to `espflash` explicitly if automatic discovery is ambiguous.

From another terminal, send the verified sample and request five iterations:

```sh
python3 scripts/usb-stream.py PORT /path/to/verified-sample.m2v \
  --benchmark-iterations 5 \
  --expected-frames 13 \
  --expected-checksum 0x0a1e33358bfa7208
```

The script computes and transmits the FNV-1a-64 guard, waits for the firmware
handshake, sends over high-speed USB CDC, and waits for `DVDP4-BENCH-OK/1`. It
also validates the frame count, checksum, and a minimum 24.0 fps when requested.
Compare that summary's input size, decoded-frame count, checksum,
`cycles_per_frame`, and `fps` with the uninstrumented values
above. The current harness does not reproduce the historical corrected-profile
number. Record the new ELF digest and complete output rather than assuming a
rebuilt image will reproduce the historical cycle count exactly.
